import type { FileIndex, RetrievalLevel, SymbolInfo, SymbolKind } from "./types.js";

export type AceCommand =
  | "inspect"
  | "locate"
  | "search"
  | "refs"
  | "ls"
  | "stats"
  | "reindex"
  | "query";

export type ErrorCode =
  | "usage"
  | "internal"
  | "not_found"
  | "unsupported"
  | "no_match"
  | "ambiguous";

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
}

export interface SearchData {
  query: string;
  exact: boolean;
  from?: string;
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

export interface RefsData {
  symbol: string;
  exact: boolean;
  from?: string;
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
}

export interface QueryData {
  query: string;
  from?: string;
  explain?: boolean;
  results: QueryMatch[];
}

export interface SearchCandidate {
  file: FileIndex;
  symbol: SymbolInfo;
  score: number;
  reasons: string[];
}

export interface FileCandidate {
  file: FileIndex;
  score: number;
  reasons: string[];
}

export interface ReferenceCandidate {
  file: FileIndex;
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
