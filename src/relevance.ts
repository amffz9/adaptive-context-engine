const QUERY_STOPWORDS = new Set([
  "a",
  "an",
  "and",
  "are",
  "does",
  "do",
  "by",
  "for",
  "from",
  "how",
  "in",
  "is",
  "of",
  "on",
  "or",
  "the",
  "to",
  "was",
  "were",
  "what",
  "when",
  "where",
  "which",
  "why",
  "with",
]);

export interface QueryTerms {
  rawQuery: string;
  normalizedRawQuery: string;
  rawTokens: string[];
  semanticTokens: string[];
}

export function normalizeText(text: string): string {
  return text.toLowerCase();
}

// Splits on `.` (JS/TS/Python), `\` (PHP namespaces), and `::` (C++/Rust/PHP static).
export function lastQualifiedSegment(text: string): string {
  const parts = text.split(/\.|\\|::/).filter(Boolean);
  return parts.at(-1) ?? text;
}

// Escapes SQL LIKE wildcards so user queries containing `_` or `%` match
// literally. Pair with `ESCAPE '\'` in the statement.
export function escapeLikePattern(text: string): string {
  return text.replace(/[\\%_]/g, (match) => `\\${match}`);
}

export function tokenizeText(text: string): string[] {
  return Array.from(
    new Set(
      text
        .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
        .split(/[^A-Za-z0-9$]+/)
        .map((part) => part.trim().toLowerCase())
        .filter(Boolean)
    )
  );
}

export function normalizePath(text: string): string {
  return normalizeText(text).replace(/\\/g, "/");
}

export function lastPathSegment(text: string): string {
  const parts = normalizePath(text).split("/").filter(Boolean);
  return parts.at(-1) ?? normalizePath(text);
}

export function requiredSemanticHits(totalTokens: number): number {
  if (totalTokens === 0) return 0;
  return totalTokens >= 3 ? 2 : 1;
}

export function pathPrefixSimilarity(a?: string, b?: string): number {
  if (!a || !b) return 0;

  const aParts = normalizePath(a).split("/").filter(Boolean);
  const bParts = normalizePath(b).split("/").filter(Boolean);
  let count = 0;

  while (count < aParts.length && count < bParts.length && aParts[count] === bParts[count]) {
    count++;
  }

  return count;
}

function extensionTokens(query: string): Set<string> {
  if (!/[./\\]/.test(query)) {
    return new Set();
  }

  const tokens = new Set<string>();
  const matches = query.matchAll(/\.([A-Za-z0-9]+)/g);
  for (const match of matches) {
    const extension = match[1]?.trim().toLowerCase();
    if (extension) {
      tokens.add(extension);
    }
  }
  return tokens;
}

export function buildQueryTerms(query: string): QueryTerms {
  const rawTokens = tokenizeText(query);
  const ignoredExtensions = extensionTokens(query);
  const semanticTokens = rawTokens.filter(
    (token) => !QUERY_STOPWORDS.has(token) && !ignoredExtensions.has(token)
  );

  return {
    rawQuery: query,
    normalizedRawQuery: normalizeText(query.trim()),
    rawTokens,
    semanticTokens,
  };
}
