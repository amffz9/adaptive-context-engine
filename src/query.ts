import type { QueryCandidate, QueryMatch, QueryMode } from "./contracts.js";
import type { DenseCandidate } from "./index-store.js";
import type { SymbolInfo, SymbolKind } from "./types.js";
import type { QueryTerms } from "./relevance.js";
import { compareCodePoints } from "./util.js";
import {
  buildQueryTerms,
  lastPathSegment,
  lastQualifiedSegment,
  normalizePath,
  normalizeText,
  pathPrefixSimilarity,
  requiredSemanticHits,
} from "./relevance.js";

const MAX_SYMBOLS_PER_FILE = 2;

/**
 * Reciprocal-rank-fusion constants (hybrid mode). Raw RRF values are tiny
 * (1/(60+rank) ~ 0.016), so every fused score is multiplied by RRF_SCALE so
 * the numbers render sensibly next to lexical scores and the relative
 * score-drop cutoff keeps working unchanged.
 */
const RRF_K = 60;
const RRF_SCALE = 1000;
const RRF_WEIGHT_LEXICAL = 1.0;
const RRF_WEIGHT_DENSE = 0.7;
const RRF_WEIGHT_FILE = 0.8;
/** Dense-mode symbol scores are cosine similarity scaled into the same range. */
const DENSE_SCALE = 1000;
/** File matches derived from a symbol in hybrid/dense mode sit just below it. */
const COLLAPSE_EPSILON = 0.01;

export type { QueryMode };

export interface QueryOptions {
  query: string;
  from?: string;
  max?: number;
  exact?: boolean;
  kindFilter?: SymbolKind[];
  symbolsOnly?: boolean;
  filesOnly?: boolean;
  applyScoreCutoff?: boolean;
  /** Ranking mode; defaults to "lexical" (output identical to pre-dense behaviour). */
  mode?: QueryMode;
  /** Dense (embedding) hits keyed by symbol id; ignored in lexical mode. */
  dense?: DenseCandidate[];
}

interface PreparedQuery {
  terms: QueryTerms;
  normalizedPathQuery: string;
  minimumSemanticHits: number;
}

interface PreparedCandidate {
  candidate: QueryCandidate;
  normalizedPath: string;
  basename: string;
  pathBias: number;
}

function prepareQuery(options: QueryOptions): PreparedQuery {
  const terms = buildQueryTerms(options.query);
  return {
    terms,
    normalizedPathQuery: normalizePath(options.query.trim()),
    minimumSemanticHits: requiredSemanticHits(terms.semanticTokens.length),
  };
}

function prepareCandidate(candidate: QueryCandidate, options: QueryOptions): PreparedCandidate {
  return {
    candidate,
    normalizedPath: normalizePath(candidate.file.relativePath),
    basename: lastPathSegment(candidate.file.relativePath),
    pathBias: pathPrefixSimilarity(options.from, candidate.file.relativePath),
  };
}

function rrf(rank: number | undefined, weight: number): number {
  return rank ? (RRF_SCALE * weight) / (RRF_K + rank) : 0;
}

interface SymbolMatchFields {
  score: number;
  matchedOn: string[];
  primaryReason: string;
  reasons: string[];
  matchedTokens: string[];
  matchedSemanticTokens: number;
  totalSemanticTokens: number;
}

/** Shared QueryMatch constructor for symbol matches (lexical and dense paths). */
function buildSymbolMatch(
  candidate: QueryCandidate,
  symbol: SymbolInfo,
  fields: SymbolMatchFields
): QueryMatch {
  return {
    file: candidate.file.relativePath,
    line: symbol.lineStart,
    kind: symbol.kind,
    symbol: symbol.name,
    signature: symbol.signature,
    score: fields.score,
    matchedOn: fields.matchedOn,
    suggestedCommand: `ace inspect ${candidate.file.relativePath} --symbol ${symbol.name}`,
    matchType: "symbol",
    primaryReason: fields.primaryReason,
    reasons: fields.reasons,
    matchedTokens: fields.matchedTokens,
    matchedSemanticTokens: fields.matchedSemanticTokens,
    totalSemanticTokens: fields.totalSemanticTokens,
  };
}

/** Symbol match for a dense hit that did not pass the lexical gate. */
function buildDenseSymbolMatch(
  candidate: QueryCandidate,
  symbol: SymbolInfo,
  hit: DenseCandidate,
  options: QueryOptions,
  preparedQuery: PreparedQuery
): QueryMatch | null {
  if (options.kindFilter?.length && !options.kindFilter.includes(symbol.kind)) {
    return null;
  }
  const terms = preparedQuery.terms;
  if (options.exact) {
    const queryText = terms.normalizedRawQuery;
    const name = normalizeText(symbol.name);
    const qualified = normalizeText(lastQualifiedSegment(symbol.name));
    if (name !== queryText && qualified !== queryText) return null;
  }
  const match = buildSymbolMatch(candidate, symbol, {
    score: 0,
    matchedOn: ["dense"],
    primaryReason: "dense",
    reasons: ["dense"],
    matchedTokens: [],
    matchedSemanticTokens: 0,
    totalSemanticTokens: terms.semanticTokens.length,
  });
  match.denseRank = hit.rank;
  match.denseSimilarity = hit.similarity;
  return match;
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

function scoreSymbol(
  preparedCandidate: PreparedCandidate,
  symbol: SymbolInfo,
  options: QueryOptions,
  preparedQuery: PreparedQuery
): QueryMatch | null {
  if (options.kindFilter?.length && !options.kindFilter.includes(symbol.kind)) {
    return null;
  }

  const candidate = preparedCandidate.candidate;
  const terms = preparedQuery.terms;
  const matchedOn = new Set<string>();
  const matchedTokens = new Set<string>();
  const reasons = new Set<string>();
  const name = normalizeText(symbol.name);
  const qualified = normalizeText(lastQualifiedSegment(symbol.name));
  const signature = normalizeText(symbol.signature);
  const doc = normalizeText(symbol.docComment ?? "");
  const path = preparedCandidate.normalizedPath;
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

  if (!options.exact && matchedTokens.size < preparedQuery.minimumSemanticHits) {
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

  const pathBias = preparedCandidate.pathBias;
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

  const match = buildSymbolMatch(candidate, symbol, {
    score,
    matchedOn: Array.from(matchedOn),
    primaryReason,
    reasons: Array.from(reasons),
    matchedTokens: orderedTokens(terms.semanticTokens, matchedTokens),
    matchedSemanticTokens: matchedTokens.size,
    totalSemanticTokens: terms.semanticTokens.length,
  });
  match.lexicalScore = score;
  return match;
}

function scoreFile(
  preparedCandidate: PreparedCandidate,
  options: QueryOptions,
  preparedQuery: PreparedQuery
): QueryMatch | null {
  const candidate = preparedCandidate.candidate;
  const terms = preparedQuery.terms;
  const matchedOn = new Set<string>();
  const matchedTokens = new Set<string>();
  const reasons = new Set<string>(candidate.reasons);
  const path = preparedCandidate.normalizedPath;
  const basename = preparedCandidate.basename;
  const normalizedQuery = preparedQuery.normalizedPathQuery;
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

  if (!options.exact && matchedTokens.size < preparedQuery.minimumSemanticHits) {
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

  const pathBias = preparedCandidate.pathBias;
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
  const pathCmp = compareCodePoints(a.file, b.file);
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

function collapseSymbolToFileMatch(match: QueryMatch, mode: QueryMode): QueryMatch {
  const collapsed: QueryMatch = {
    file: match.file,
    score:
      mode === "lexical"
        ? Math.max(match.score - 80, 0)
        : Math.max(match.score - COLLAPSE_EPSILON, 0),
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
  if (mode !== "lexical") {
    if (match.lexicalScore !== undefined) collapsed.lexicalScore = match.lexicalScore;
    if (match.lexicalRank !== undefined) collapsed.lexicalRank = match.lexicalRank;
    if (match.denseRank !== undefined) collapsed.denseRank = match.denseRank;
    if (match.denseSimilarity !== undefined) collapsed.denseSimilarity = match.denseSimilarity;
  }
  return collapsed;
}

/** Sort by a numeric key desc, then by the usual file/line tie-breakers. */
function sortByKeyDesc(key: (m: QueryMatch) => number) {
  return (a: QueryMatch, b: QueryMatch): number => {
    const diff = key(b) - key(a);
    if (diff !== 0) return diff;
    const pathCmp = compareCodePoints(a.file, b.file);
    if (pathCmp !== 0) return pathCmp;
    return (a.line ?? 0) - (b.line ?? 0);
  };
}

/**
 * Collect symbol matches for the requested mode.
 *
 * - lexical: token-gated lexical scorer only; `score` is the lexical score.
 * - hybrid:  union of lexical matches and dense hits; `score` is scaled RRF
 *            over `lexicalRank` (weight 1.0) and `denseRank` (weight 0.7).
 * - dense:   dense hits only; `score` is cosine similarity * DENSE_SCALE.
 */
function collectSymbolMatches(
  preparedCandidates: PreparedCandidate[],
  options: QueryOptions,
  mode: QueryMode,
  preparedQuery: PreparedQuery
): QueryMatch[] {
  const denseById = new Map<number, DenseCandidate>();
  if (mode !== "lexical") {
    for (const hit of options.dense ?? []) {
      if (!denseById.has(hit.symbolId)) denseById.set(hit.symbolId, hit);
    }
  }

  const lexical: QueryMatch[] = [];
  const denseOnly: QueryMatch[] = [];

  for (const preparedCandidate of preparedCandidates) {
    const candidate = preparedCandidate.candidate;
    for (const symbol of candidate.file.symbols) {
      const hit = symbol.id !== undefined ? denseById.get(symbol.id) : undefined;
      const match = mode === "dense"
        ? null
        : scoreSymbol(preparedCandidate, symbol, options, preparedQuery);
      if (match) {
        if (hit) {
          match.denseRank = hit.rank;
          match.denseSimilarity = hit.similarity;
          match.reasons = [...(match.reasons ?? []), "dense"];
          match.matchedOn = [...match.matchedOn, "dense"];
        }
        lexical.push(match);
      } else if (hit) {
        const denseMatch = buildDenseSymbolMatch(candidate, symbol, hit, options, preparedQuery);
        if (denseMatch) denseOnly.push(denseMatch);
      }
    }
  }

  if (mode === "lexical") {
    return lexical;
  }

  if (mode === "dense") {
    for (const match of denseOnly) {
      match.score = (match.denseSimilarity ?? 0) * DENSE_SCALE;
    }
    return denseOnly;
  }

  // hybrid: rank lexical matches by their lexical score, then fuse.
  lexical.sort(sortByKeyDesc((m) => m.lexicalScore ?? m.score));
  lexical.forEach((match, index) => {
    match.lexicalRank = index + 1;
  });
  const fused = [...lexical, ...denseOnly];
  for (const match of fused) {
    match.score =
      rrf(match.lexicalRank, RRF_WEIGHT_LEXICAL) + rrf(match.denseRank, RRF_WEIGHT_DENSE);
  }
  return fused;
}

export function runQuery(candidates: QueryCandidate[], options: QueryOptions): QueryMatch[] {
  const mode: QueryMode = options.mode ?? "lexical";
  const preparedQuery = prepareQuery(options);
  const preparedCandidates = candidates.map((candidate) => prepareCandidate(candidate, options));
  const symbolMatches = collectSymbolMatches(preparedCandidates, options, mode, preparedQuery);
  const fileMatches: QueryMatch[] = [];

  const bestSymbolByFile = new Map<string, QueryMatch>();
  for (const match of symbolMatches) {
    const current = bestSymbolByFile.get(match.file);
    if (!current || sortQueryMatches(match, current) < 0) {
      bestSymbolByFile.set(match.file, match);
    }
  }

  if (!options.symbolsOnly) {
    const scoredFiles: QueryMatch[] = [];
    for (const preparedCandidate of preparedCandidates) {
      const candidate = preparedCandidate.candidate;
      const fileMatch = mode === "dense"
        ? null
        : scoreFile(preparedCandidate, options, preparedQuery);
      if (fileMatch) {
        scoredFiles.push(fileMatch);
      } else {
        const best = bestSymbolByFile.get(candidate.file.relativePath);
        if (best) fileMatches.push(collapseSymbolToFileMatch(best, mode));
      }
    }
    if (mode === "hybrid") {
      // File matches are ranked by their lexical file score and fused with the
      // same scaled RRF so they are comparable to symbol scores.
      scoredFiles.sort(sortByKeyDesc((m) => m.score));
      scoredFiles.forEach((match, index) => {
        match.lexicalScore = match.score;
        match.lexicalRank = index + 1;
        match.score = rrf(index + 1, RRF_WEIGHT_FILE);
      });
    }
    fileMatches.push(...scoredFiles);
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
