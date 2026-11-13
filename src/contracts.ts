import type { FileIndex, RetrievalLevel, SymbolInfo, SymbolKind } from "./types.js";

export type AceCommand =
  | "inspect"
  | "locate"
  | "search"
  | "refs"
  | "ls"
  | "stats"
  | "reindex"
  | "query"
  | "embed"
  | "cache"
  | "benchmark";

export type ErrorCode =
  | "usage"
  | "internal"
  | "not_found"
  | "unsupported"
  | "no_match"
  | "ambiguous"
  | "embed_unavailable";

export interface CommandError {
  code: ErrorCode;
  message: string;
}

export interface Suggestion {
  label: string;
  command: string;
}

export interface ResultStats {
  resultCount?: number;
  estimatedTokens?: number;
  returnedTokens?: number;
  indexedFiles?: number;
  indexedSymbols?: number;
  cacheElapsedMs?: number;
}

export interface CommandEnvelope<T> {
  ok: boolean;
  command: AceCommand | string;
  root: string;
  data: T | null;
  error?: CommandError;
  warnings: string[];
  suggestions: Suggestion[];
  stats: ResultStats;
  /** Present only for JSON output when daemon routing fell back in-process. */
  diagnostics?: { daemonFallback?: string };
}

export interface InspectData {
  file: string;
  level: RetrievalLevel;
  symbols?: string[];
  kinds?: SymbolKind[];
  content: string;
}

export interface SearchMatch {
  file: string;
  lineStart: number;
  lineEnd: number;
  kind: SymbolKind;
  name: string;
  signature: string;
  exported: boolean;
  score: number;
  reasons: string[];
  tokens: number;
  /** The symbol's name matched the query (exact, prefix, or substring). */
  nameMatch: boolean;
}

export interface SearchData {
  query: string;
  exact: boolean;
  from?: string;
  /** Some result matched by name; false means every result is a partial match. */
  nameMatched: boolean;
  results: SearchMatch[];
}

export interface LocateMatch {
  file: string;
  score: number;
  matchedOn: string[];
  suggestedCommand: string;
}

export interface LocateData {
  query: string;
  exact: boolean;
  from?: string;
  results: LocateMatch[];
}

export interface RefsDefinition {
  file: string;
  lineStart: number;
  lineEnd: number;
  kind: SymbolKind;
  name: string;
  signature: string;
  exported: boolean;
}

export interface RefsReference {
  file: string;
  line: number;
  column: number;
  /** "member" = member access such as `obj.method()`, `p->draw()`, `Foo::bar()`. */
  kind: "export" | "import" | "usage" | "member";
  name: string;
  source?: string;
  contextSymbol?: string;
  score: number;
}

/** Describes the syntactic matching performed by `ace refs`. */
export interface RefsMatchSemantics {
  /** Results are occurrences with matching names, not resolved binding identities. */
  kind: "name-based-candidates";
  bindingResolution: false;
  caseSensitive: false;
  /** Exact matching accepts either a complete qualified name or its last segment. */
  qualifiedNameMatching: "full-or-last-segment";
}

export interface RefsData {
  symbol: string;
  exact: boolean;
  from?: string;
  matchSemantics: RefsMatchSemantics;
  definitions: RefsDefinition[];
  exports: RefsReference[];
  imports: RefsReference[];
  usages: RefsReference[];
  /** Member accesses (`obj.method()`, `p->draw()`, `Foo::bar()`); JSON kind "member". */
  members: RefsReference[];
}

export interface DirectoryFileEntry {
  relativePath: string;
  symbolCount: number;
  totalTokens: number;
  symbols: string[];
  depth: number;
  /** False for files ace can't parse into symbols (unsupported type or binary-skipped). */
  parsed: boolean;
}

export interface LsData {
  dir: string;
  tree: boolean;
  files: DirectoryFileEntry[];
}

export interface StatsLanguageEntry {
  extension: string;
  files: number;
}

export interface StatsData {
  project: string;
  indexedFiles: number;
  totalSymbols: number;
  fullReadTokens: number;
  signatureTokens: number;
  savingsPct: number;
  languages: StatsLanguageEntry[];
  /** Files ace parsed into symbols (a subset of indexedFiles). */
  parsedFiles: number;
  /** Files ace indexed for their token count only (no symbols extracted). */
  rawFiles: number;
  /** Total tokens across rawFiles. */
  rawFileTokens: number;
  /** Embedding coverage; absent when the index was never embedded. */
  vectors?: StatsVectorsInfo;
}

export interface StatsVectorsInfo {
  model: string | null;
  dtype: string | null;
  dim: number | null;
  embedded: number;
  total: number;
}

export interface ReindexData {
  indexed: number;
  elapsedMs: number;
}

export interface QueryMatch {
  file: string;
  line?: number;
  kind?: SymbolKind;
  symbol?: string;
  signature?: string;
  score: number;
  matchedOn: string[];
  suggestedCommand: string;
  matchType?: "symbol" | "file";
  primaryReason?: string;
  reasons?: string[];
  matchedTokens?: string[];
  matchedSemanticTokens?: number;
  totalSemanticTokens?: number;
  /** Lexical (token/name) score before fusion; absent for dense-only hits. */
  lexicalScore?: number;
  /** 1-based rank among lexical symbol matches (hybrid mode). */
  lexicalRank?: number;
  /** 1-based rank among dense (embedding) hits (hybrid/dense mode). */
  denseRank?: number;
  /** Cosine similarity to the query embedding (hybrid/dense mode). */
  denseSimilarity?: number;
}

export type QueryMode = "lexical" | "hybrid" | "dense";

export interface QueryData {
  query: string;
  from?: string;
  explain?: boolean;
  /** How results were ranked: lexical only, hybrid RRF, or dense only. */
  mode?: QueryMode;
  results: QueryMatch[];
}

export interface EmbedData {
  model: string;
  device: string;
  dtype: string;
  dim: number;
  embedded: number;
  reused: number;
  total: number;
  batchSize: number;
  writeBatchSize: number;
  batchTrials: Array<{
    batchSize: number;
    elapsedMs: number;
    symbolsPerSecond: number;
    error?: string;
  }>;
  profile: boolean;
  timings: {
    modelLoadMs: number;
    prepareMs: number;
    cacheMs: number;
    tuneMs: number;
    inferenceMs: number;
    postProcessMs: number;
    writeMs: number;
  };
  elapsedMs: number;
}

export interface EmbedBenchmarkResult {
  device: string;
  dtype: string;
  batchSize: number;
  modelLoadMs: number;
  elapsedMs: number;
  symbolsPerSecond: number;
  error?: string;
}

export interface EmbedBenchmarkData {
  model: string;
  sampleSize: number;
  results: EmbedBenchmarkResult[];
  recommended?: {
    device: string;
    dtype: string;
    batchSize: number;
    symbolsPerSecond: number;
  };
}

export interface SearchCandidate {
  file: FileIndex;
  symbol: SymbolInfo;
  score: number;
  reasons: string[];
}

/** File metadata carried by query results that do not hydrate child rows. */
export interface FileIdentity {
  filePath: string;
  relativePath: string;
  fileHash: string;
  totalTokens: number;
  lastIndexed: number;
}

export interface FileCandidate {
  file: FileIdentity;
  score: number;
  reasons: string[];
}

export interface ReferenceCandidate {
  file: FileIdentity;
  line: number;
  column: number;
  kind: "export" | "import" | "usage" | "member";
  name: string;
  source?: string;
  contextSymbol?: string;
  score: number;
}

export interface QueryCandidate {
  file: FileIndex;
  seedScore: number;
  reasons: string[];
  matchedTokens: string[];
}

export interface CacheData {
  action: "list" | "prune" | "clear";
  indexes: import("./index-location.js").CacheEntry[];
  removed: string[];
}
