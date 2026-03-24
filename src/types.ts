export type SymbolKind =
  | "function"
  | "class"
  | "method"
  | "component"
  | "element"
  | "interface"
  | "type"
  | "enum"
  | "selector"
  | "variable"
  | "constant"
  | "struct"
  | "trait"
  | "impl";

export interface SymbolInfo {
  name: string;
  kind: SymbolKind;
  lineStart: number;
  lineEnd: number;
  signature: string;
  tokens: number;
  signatureTokens: number;
  children: string[];
  exported: boolean;
  parent?: string;
}

export interface ImportInfo {
  source: string;
  names: string[];
  line: number;
}

export interface FileIndex {
  filePath: string;
  relativePath: string;
  fileHash: string;
  totalTokens: number;
  symbols: SymbolInfo[];
  imports: ImportInfo[];
  lastIndexed: number;
}

export type RetrievalLevel = "L0" | "L1" | "L2" | "L3";
