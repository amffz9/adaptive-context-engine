export type SymbolKind =
  | "function"
  | "class"
  | "method"
  | "property"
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
  | "impl"
  | "namespace"
  | "macro";

export interface SymbolInfo {
  /**
   * Internal: index DB row id. Populated only when the symbol was read back
   * from the index (never set by the parser) and never rendered in output.
   */
  id?: number;
  name: string;
  kind: SymbolKind;
  lineStart: number;
  lineEnd: number;
  docComment?: string;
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
  /** Structured bindings for JavaScript/TypeScript imports and re-exports. */
  bindings?: ImportBinding[];
}

export interface ImportBinding {
  importedName: string;
  localName: string;
  line: number;
  column: number;
  localLine?: number;
  localColumn?: number;
  kind: "default" | "named" | "namespace" | "side-effect" | "other";
  typeOnly?: boolean;
}

export interface ReferenceInfo {
  kind: "import" | "export" | "usage" | "member";
  name: string;
  line: number;
  column: number;
  source?: string;
  contextSymbol?: string;
}

export interface FileIndex {
  filePath: string;
  relativePath: string;
  fileHash: string;
  totalTokens: number;
  symbols: SymbolInfo[];
  imports: ImportInfo[];
  references: ReferenceInfo[];
  lastIndexed: number;
  /** False for files ace can't parse into symbols (unsupported type or binary-skipped). */
  parsed: boolean;
}

export type RetrievalLevel = "L0" | "L1" | "L2" | "L3";

export const VALID_SYMBOL_KINDS: readonly SymbolKind[] = [
  "function",
  "class",
  "method",
  "property",
  "component",
  "element",
  "interface",
  "type",
  "enum",
  "selector",
  "variable",
  "constant",
  "struct",
  "trait",
  "impl",
  "namespace",
  "macro",
];
