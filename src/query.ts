import type { QueryCandidate, QueryMatch } from "./contracts.js";
import type { SymbolInfo, SymbolKind } from "./types.js";
import {
  buildQueryTerms,
  lastPathSegment,
  lastQualifiedSegment,
  normalizePath,
  normalizeText,
  pathPrefixSimilarity,
} from "./relevance.js";

const MAX_SYMBOLS_PER_FILE = 2;

interface QueryOptions {
  query: string;
  from?: string;
  max?: number;
  exact?: boolean;
  kindFilter?: SymbolKind[];
  symbolsOnly?: boolean;
  filesOnly?: boolean;
  applyScoreCutoff?: boolean;
}

function addBucketMatches(
  bucket: string,
  tokens: string[],
  haystack: string,
  matchedOn: Set<string>,
  matchedTokens: Set<string>
): string[] {
  const hits: string[] = [];
  for (const token of tokens) {
    if (!haystack.includes(token)) continue;
    hits.push(token);
    matchedTokens.add(token);
    matchedOn.add(`${bucket}:${token}`);
  }
  return hits;
}

function orderedTokens(tokens: string[], values: Set<string>): string[] {
  return tokens.filter((token) => values.has(token));
}

function requiredSemanticHits(totalTokens: number): number {
  if (totalTokens === 0) return 0;
  return totalTokens >= 3 ? 2 : 1;
}

function scoreSymbol(
  candidate: QueryCandidate,
  symbol: SymbolInfo,
  options: QueryOptions
): QueryMatch | null {
  if (options.kindFilter?.length && !options.kindFilter.includes(symbol.kind)) {
    return null;
  }

  const terms = buildQueryTerms(options.query);
  const matchedOn = new Set<string>();
  const matchedTokens = new Set<string>();
  const reasons = new Set<string>();
  const name = normalizeText(symbol.name);
  const qualified = normalizeText(lastQualifiedSegment(symbol.name));
  const signature = normalizeText(symbol.signature);
  const doc = normalizeText(symbol.docComment ?? "");
  const path = normalizePath(candidate.file.relativePath);
  const queryText = terms.normalizedRawQuery;

  const exactName = name === queryText;
  const exactQualified = qualified === queryText;
  const prefixName =
    !exactName &&
    !exactQualified &&
    !!queryText &&
    (name.startsWith(queryText) || qualified.startsWith(queryText));

  const nameHits = addBucketMatches(
    "name",
    terms.semanticTokens,
    `${name} ${qualified}`,
    matchedOn,
    matchedTokens
  );
  const signatureHits = addBucketMatches(
    "signature",
    terms.semanticTokens,
    signature,
    matchedOn,
    matchedTokens
  );
  const docHits = addBucketMatches("doc", terms.semanticTokens, doc, matchedOn, matchedTokens);
  const pathHits = addBucketMatches("path", terms.semanticTokens, path, matchedOn, matchedTokens);

  if (options.exact && !exactName && !exactQualified) {
    return null;
  }

  const minimumHits = requiredSemanticHits(terms.semanticTokens.length);
  if (!options.exact && matchedTokens.size < minimumHits) {
    return null;
  }

  let score = matchedTokens.size * 220;
  if (matchedTokens.size === terms.semanticTokens.length && matchedTokens.size > 1) {
    score += 220;
    reasons.add("full-coverage");
  }

  if (exactName) {
    score += 1600;
    reasons.add("exact-name");
  } else if (exactQualified) {
    score += 1525;
    reasons.add("exact-qualified");
  } else if (prefixName) {
    score += 1000;
    reasons.add("prefix-name");
  } else if (nameHits.length > 0) {
    score += 760;
    reasons.add("name-token");
  }

  if (pathHits.length > 0) {
    score += 120;
    reasons.add("path-token");
  }
  if (signatureHits.length > 0) {
    score += 70;
    reasons.add("signature-token");
  }
  if (docHits.length > 0) {
    score += 65;
    reasons.add("doc-token");
  }
  if (symbol.exported) {
    score += 25;
    reasons.add("exported");
  }

  const pathBias = pathPrefixSimilarity(options.from, candidate.file.relativePath);
  if (pathBias > 0) {
    score += pathBias * 12;
    reasons.add("path-bias");
  }

  const primaryReason = exactName || exactQualified
    ? "exact"
    : prefixName
      ? "prefix"
      : nameHits.length > 0
        ? "name"
        : docHits.length > 0
          ? "doc"
          : signatureHits.length > 0
            ? "signature"
            : pathHits.length > 0
              ? "path"
              : "candidate";

  return {
    file: candidate.file.relativePath,
    line: symbol.lineStart,
    kind: symbol.kind,
    symbol: symbol.name,
    signature: symbol.signature,
    score,
    matchedOn: Array.from(matchedOn),
    suggestedCommand: `ace inspect ${candidate.file.relativePath} --symbol ${symbol.name}`,
    matchType: "symbol",
    primaryReason,
    reasons: Array.from(reasons),
    matchedTokens: orderedTokens(terms.semanticTokens, matchedTokens),
    matchedSemanticTokens: matchedTokens.size,
    totalSemanticTokens: terms.semanticTokens.length,
  };
}

function scoreFile(candidate: QueryCandidate, options: QueryOptions): QueryMatch | null {
  const terms = buildQueryTerms(options.query);
  const matchedOn = new Set<string>();
  const matchedTokens = new Set<string>();
  const reasons = new Set<string>(candidate.reasons);
  const path = normalizePath(candidate.file.relativePath);
  const basename = lastPathSegment(candidate.file.relativePath);
  const normalizedQuery = normalizePath(options.query.trim());
  const importHaystack = normalizeText(
    candidate.file.imports.map((entry) => `${entry.source} ${entry.names.join(" ")}`).join(" ")
  );

  for (const token of candidate.matchedTokens) {
    matchedTokens.add(token);
    matchedOn.add(`candidate:${token}`);
  }

  const exactPath = path === normalizedQuery;
  const exactBasename = basename === normalizedQuery;
  const prefixPath =
    !exactPath &&
    !exactBasename &&
    !!normalizedQuery &&
    (path.startsWith(normalizedQuery) || basename.startsWith(normalizedQuery));
  const pathHits = addBucketMatches("path", terms.semanticTokens, path, matchedOn, matchedTokens);
  const importHits = addBucketMatches(
    "import",
    terms.semanticTokens,
    importHaystack,
    matchedOn,
    matchedTokens
  );

  if (options.exact && !exactPath && !exactBasename) {
    return null;
  }

  const minimumHits = requiredSemanticHits(terms.semanticTokens.length);
  if (!options.exact && matchedTokens.size < minimumHits) {
    return null;
  }

  let score = matchedTokens.size * 190 + Math.min(candidate.seedScore, 180);
  if (matchedTokens.size === terms.semanticTokens.length && matchedTokens.size > 1) {
    score += 180;
    reasons.add("full-coverage");
  }

  if (exactPath) {
    score += 1700;
    reasons.add("exact-path");
  } else if (exactBasename) {
    score += 1625;
    reasons.add("exact-basename");
  } else if (prefixPath) {
    score += basename.startsWith(normalizedQuery) ? 925 : 975;
    reasons.add(basename.startsWith(normalizedQuery) ? "prefix-basename" : "prefix-path");
  } else if (pathHits.length > 0) {
    score += 520;
    reasons.add("path-token");
  }

  if (importHits.length > 0) {
    score += 80;
    reasons.add("import-token");
  }

  const pathBias = pathPrefixSimilarity(options.from, candidate.file.relativePath);
  if (pathBias > 0) {
    score += pathBias * 10;
    reasons.add("path-bias");
  }

  const primaryReason = exactPath || exactBasename
    ? "exact"
    : prefixPath
      ? "path"
      : pathHits.length > 0
        ? "path"
        : importHits.length > 0
          ? "import"
          : "candidate";

  return {
    file: candidate.file.relativePath,
    score,
    matchedOn: Array.from(matchedOn),
    suggestedCommand: `ace inspect ${candidate.file.relativePath}`,
    matchType: "file",
    primaryReason,
    reasons: Array.from(reasons),
    matchedTokens: orderedTokens(terms.semanticTokens, matchedTokens),
    matchedSemanticTokens: matchedTokens.size,
    totalSemanticTokens: terms.semanticTokens.length,
  };
}

function sortQueryMatches(a: QueryMatch, b: QueryMatch): number {
  if (b.score !== a.score) return b.score - a.score;
  if (a.matchType !== b.matchType) return a.matchType === "symbol" ? -1 : 1;
  const pathCmp = a.file.localeCompare(b.file);
  if (pathCmp !== 0) return pathCmp;
  return (a.line ?? 0) - (b.line ?? 0);
}

function applyPerFileCap(matches: QueryMatch[]): QueryMatch[] {
  const byFile = new Map<string, QueryMatch[]>();

  for (const match of matches) {
    const group = byFile.get(match.file) ?? [];
    group.push(match);
    byFile.set(match.file, group);
  }

  const limited: QueryMatch[] = [];
  for (const group of byFile.values()) {
    group.sort(sortQueryMatches);
    limited.push(...group.slice(0, MAX_SYMBOLS_PER_FILE));
  }

  return limited;
}

function shouldStopForScoreDrop(results: QueryMatch[], next: QueryMatch): boolean {
  if (results.length < 3) {
    return false;
  }

  const previous = results.at(-1);
  const top = results[0];
  if (!previous || !top) {
    return false;
  }

  return next.score < previous.score * 0.7 || next.score < top.score * 0.5;
}

function collapseSymbolToFileMatch(match: QueryMatch): QueryMatch {
  return {
    file: match.file,
    score: Math.max(match.score - 80, 0),
    matchedOn: match.matchedOn,
    suggestedCommand: `ace inspect ${match.file}`,
    matchType: "file",
    primaryReason: match.primaryReason === "prefix" || match.primaryReason === "exact"
      ? match.primaryReason
      : "candidate",
    reasons: [...(match.reasons ?? []), "symbol-derived"],
    matchedTokens: match.matchedTokens,
    matchedSemanticTokens: match.matchedSemanticTokens,
    totalSemanticTokens: match.totalSemanticTokens,
  };
}

export function runQuery(candidates: QueryCandidate[], options: QueryOptions): QueryMatch[] {
  const symbolMatches: QueryMatch[] = [];
  const fileMatches: QueryMatch[] = [];

  for (const candidate of candidates) {
    for (const symbol of candidate.file.symbols) {
      const match = scoreSymbol(candidate, symbol, options);
      if (match) {
        symbolMatches.push(match);
      }
    }
  }

  const bestSymbolByFile = new Map<string, QueryMatch>();
  for (const match of symbolMatches) {
    const current = bestSymbolByFile.get(match.file);
    if (!current || sortQueryMatches(match, current) < 0) {
      bestSymbolByFile.set(match.file, match);
    }
  }

  for (const candidate of candidates) {
    if (!options.symbolsOnly) {
      const fileMatch =
        scoreFile(candidate, options) ??
        (bestSymbolByFile.has(candidate.file.relativePath)
          ? collapseSymbolToFileMatch(bestSymbolByFile.get(candidate.file.relativePath)!)
          : null);
      if (fileMatch) {
        fileMatches.push(fileMatch);
      }
    }
  }

  const limitedSymbols = applyPerFileCap(symbolMatches);
  const allMatches = [
    ...(options.filesOnly ? [] : limitedSymbols),
    ...(options.symbolsOnly ? [] : fileMatches),
  ].sort(sortQueryMatches);
  const results: QueryMatch[] = [];
  const selectedSymbolFiles = new Set<string>();
  const max = options.max ?? 5;

  for (const match of allMatches) {
    if (results.length >= max) {
      break;
    }

    if (options.applyScoreCutoff && shouldStopForScoreDrop(results, match)) {
      break;
    }

    if (match.matchType === "file" && selectedSymbolFiles.has(match.file)) {
      continue;
    }

    results.push(match);
    if (match.matchType === "symbol") {
      selectedSymbolFiles.add(match.file);
    }
  }

  return results;
}
