import Parser from "tree-sitter";
import type {
  SymbolInfo,
  SymbolKind,
  ImportInfo,
  ReferenceInfo,
} from "./types.js";
import { estimateTokens, getExtension } from "./util.js";

// ── Language loading ───────────────────────────────────────────────

type LanguageModule = unknown;

const rawTextExtensions = new Set(["sql", "yaml", "yml"]);

const languageMap: Record<string, { module: string; sub?: string }> = {
  cs: { module: "tree-sitter-c-sharp" },
  html: { module: "tree-sitter-html" },
  htm: { module: "tree-sitter-html" },
  css: { module: "tree-sitter-css/bindings/node/index.js" },
  scss: { module: "tree-sitter-scss" },
  json: { module: "tree-sitter-json" },
  php: { module: "tree-sitter-php", sub: "php" },
  phtml: { module: "tree-sitter-php", sub: "php" },
  ts: { module: "tree-sitter-typescript", sub: "typescript" },
  tsx: { module: "tree-sitter-typescript", sub: "tsx" },
  js: { module: "tree-sitter-javascript" },
  jsx: { module: "tree-sitter-javascript" },
  mjs: { module: "tree-sitter-javascript" },
  cjs: { module: "tree-sitter-javascript" },
  py: { module: "tree-sitter-python" },
  sh: { module: "tree-sitter-bash" },
  bash: { module: "tree-sitter-bash" },
  zsh: { module: "tree-sitter-bash" },
  rs: { module: "tree-sitter-rust" },
  go: { module: "tree-sitter-go" },
  java: { module: "tree-sitter-java" },
  sql: { module: "tree-sitter-sql" },
  yaml: { module: "tree-sitter-yaml" },
  yml: { module: "tree-sitter-yaml" },
};

const loadedLanguages = new Map<string, LanguageModule>();

async function getLanguage(ext: string): Promise<LanguageModule | null> {
  const config = languageMap[ext];
  if (!config) return null;

  const cacheKey = `${config.module}:${config.sub ?? ""}`;
  if (loadedLanguages.has(cacheKey)) return loadedLanguages.get(cacheKey)!;

  try {
    const mod = await import(config.module);
    const lang = config.sub
      ? mod.default?.[config.sub] ?? mod[config.sub]
      : mod.default ?? mod["module.exports"] ?? mod;
    loadedLanguages.set(cacheKey, lang);
    return lang;
  } catch {
    return null;
  }
}

export function supportedExtensions(): string[] {
  return Object.keys(languageMap);
}

// ── Node type → SymbolKind mapping ─────────────────────────────────

const symbolKindMap: Record<string, SymbolKind> = {
  // JS/TS
  function_declaration: "function",
  generator_function_declaration: "function",
  class_declaration: "class",
  abstract_class_declaration: "class",
  method_definition: "method",
  interface_declaration: "interface",
  type_alias_declaration: "type",
  enum_declaration: "enum",
  mixin_statement: "function",
  function_statement: "function",
  // Python
  function_definition: "function",
  class_definition: "class",
  // Rust
  function_item: "function",
  struct_item: "struct",
  impl_item: "impl",
  trait_item: "trait",
  enum_item: "enum",
  // Go
  function_declaration_go: "function", // handled specially
  method_declaration: "method",
  type_declaration: "type",
  // Java
  class_body_declaration: "method",
  // C#
  constructor_declaration: "method",
  struct_declaration: "struct",
};

// Node types that have a body child we want to exclude from signatures
const bodyFieldNames = [
  "body",
  "block",
  "consequence",
  "declaration_list",
  "compound_statement",
];

// Top-level wrapper types we look inside of
const wrapperTypes = new Set([
  "export_statement",
  "export_declaration",
  "decorated_definition", // Python decorators
  "program",
  "module",
  "source_file",
]);

const recursiveContainerTypes = new Set([
  "block",
  "media_statement",
  "supports_statement",
  "keyframes_statement",
  "element",
]);

function isLineComment(text: string): boolean {
  if (text.startsWith("//")) {
    return true;
  }

  if (text.startsWith("#")) {
    return !text.startsWith("#!") && !text.startsWith("#[");
  }

  return false;
}

function isBlockCommentEnd(text: string): boolean {
  return text.includes("*/") || text.includes("-->");
}

function isBlockCommentStart(text: string): boolean {
  return text.includes("/*") || text.includes("<!--");
}

function extractLeadingDocComment(
  source: string,
  lineStart: number
): string | undefined {
  const lines = source.split(/\r?\n/);
  let end = lineStart - 2;
  if (end < 0) return undefined;

  if (lines[end].trim() === "") {
    return undefined;
  }

  if (isLineComment(lines[end].trim())) {
    let start = end;
    while (start > 0 && isLineComment(lines[start - 1].trim())) {
      start--;
    }

    if (start > 0 && lines[start - 1].trim() !== "") {
      return undefined;
    }

    return lines.slice(start, end + 1).join("\n").trimEnd();
  }

  if (isBlockCommentEnd(lines[end].trim())) {
    let start = end;
    while (start >= 0) {
      const trimmed = lines[start].trim();
      if (trimmed === "") {
        return undefined;
      }
      if (isBlockCommentStart(trimmed)) {
        break;
      }
      start--;
    }

    if (start < 0) {
      return undefined;
    }

    if (start > 0 && lines[start - 1].trim() !== "") {
      return undefined;
    }

    return lines.slice(start, end + 1).join("\n").trimEnd();
  }

  return undefined;
}

// ── Signature extraction ───────────────────────────────────────────

function extractSignature(node: Parser.SyntaxNode, source: string): string {
  // Find the body child
  for (const fieldName of bodyFieldNames) {
    const body = node.childForFieldName(fieldName);
    if (body) {
      // Signature = text from node start to body start, trimmed
      const sigEnd = body.startIndex;
      const sig = source.slice(node.startIndex, sigEnd).trim();
      // Clean up trailing opening braces/colons
      return sig.replace(/\s*[{:]\s*$/, "").replace(/\s+/g, " ");
    }
  }

  // Some grammars expose the body as an unnamed child rather than a field.
  const bodyNode = node.children.find((child) =>
    ["block", "compound_statement", "declaration_list"].includes(child.type)
  );
  if (bodyNode) {
    const sig = source.slice(node.startIndex, bodyNode.startIndex).trim();
    return sig.replace(/\s*[{:]\s*$/, "").replace(/\s+/g, " ");
  }

  // No body found — take the first line
  const text = node.text;
  const firstLine = text.split("\n")[0];
  return firstLine.replace(/\s*[{:]\s*$/, "").trim();
}

function getNodeName(node: Parser.SyntaxNode): string {
  // Try common field names for the name
  for (const field of ["name", "declarator"]) {
    const nameNode = node.childForFieldName(field);
    if (nameNode) {
      // For variable_declarator, get the name inside it
      const inner = nameNode.childForFieldName("name");
      return inner?.text ?? nameNode.text;
    }
  }

  // For type_declaration in Go, look inside type_spec
  for (const child of node.children) {
    if (child.type === "type_spec") {
      const nameNode = child.childForFieldName("name");
      if (nameNode) return nameNode.text;
    }
  }

  for (const child of node.children) {
    if (
      [
        "name",
        "identifier",
        "type_identifier",
        "property_identifier",
        "field_identifier",
        "variable_name",
      ].includes(child.type)
    ) {
      return child.text;
    }
  }

  return "<anonymous>";
}

function normalizeWhitespace(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

function extractAssignmentSignature(
  node: Parser.SyntaxNode,
  source: string
): string {
  const right = node.childForFieldName("right");

  if (right) {
    for (const fieldName of bodyFieldNames) {
      const body = right.childForFieldName(fieldName);
      if (body) {
        const sig = source.slice(node.startIndex, body.startIndex).trim();
        return normalizeWhitespace(
          sig.replace(/\s*=>\s*$/, "").replace(/\s*[{:]\s*$/, "")
        );
      }
    }

    const bodyNode = right.children.find((child) =>
      ["statement_block", "block", "compound_statement", "declaration_list"].includes(
        child.type
      )
    );
    if (bodyNode) {
      const sig = source.slice(node.startIndex, bodyNode.startIndex).trim();
      return normalizeWhitespace(
        sig.replace(/\s*=>\s*$/, "").replace(/\s*[{:]\s*$/, "")
      );
    }
  }

  return normalizeWhitespace(
    node.text.split("\n")[0].replace(/\s*;\s*$/, "").replace(/\s*[{:]\s*$/, "")
  );
}

function createSymbolInfo(
  name: string,
  kind: SymbolKind,
  node: Parser.SyntaxNode,
  source: string,
  signature: string,
  exported: boolean,
  parent?: string
): SymbolInfo {
  return {
    name,
    kind,
    lineStart: node.startPosition.row + 1,
    lineEnd: node.endPosition.row + 1,
    docComment: extractLeadingDocComment(source, node.startPosition.row + 1),
    signature,
    tokens: estimateTokens(node.text),
    signatureTokens: estimateTokens(signature),
    children: [],
    exported,
    parent,
  };
}

function isConstantStyleName(name: string): boolean {
  const normalized = name.replace(/^\$/, "");
  return /^[A-Z][A-Z0-9_]*$/.test(normalized);
}

function declarationPrefix(
  node: Parser.SyntaxNode,
  elementTypes: Set<string>
): string {
  const parts: string[] = [];
  for (const child of node.children) {
    if (elementTypes.has(child.type)) break;
    if ([",", ";"].includes(child.type)) continue;
    parts.push(child.text);
  }

  return normalizeWhitespace(parts.join(" "));
}

function declarationSignature(
  node: Parser.SyntaxNode,
  element: Parser.SyntaxNode,
  source: string
): string {
  const prefix = declarationPrefix(node, new Set([element.type]));
  const text = normalizeWhitespace(element.text.replace(/\s*;\s*$/, ""));
  return normalizeWhitespace([prefix, text].filter(Boolean).join(" "));
}

function declarationElements(
  node: Parser.SyntaxNode,
  elementTypes: string[]
): Parser.SyntaxNode[] {
  return node.children.filter((child) => elementTypes.includes(child.type));
}

function classifyAssignedKind(name: string, parentName?: string): SymbolKind {
  if (isConstantStyleName(name)) {
    return "constant";
  }

  return parentName ? "property" : "variable";
}

function extractAssignedValueSymbol(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string
): SymbolInfo | null {
  if (!["assignment", "assignment_expression"].includes(node.type)) {
    return null;
  }

  const left =
    node.childForFieldName("left") ??
    node.children.find((child) =>
      ["identifier", "variable_name"].includes(child.type)
    );
  if (!left || !["identifier", "variable_name"].includes(left.type)) {
    return null;
  }

  const name = left.text;
  return createSymbolInfo(
    name,
    classifyAssignedKind(name, parentName),
    node,
    source,
    extractAssignmentSignature(node, source),
    exported,
    parentName
  );
}

function extractVariableDeclarationSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string
): SymbolInfo[] {
  const declarationKind =
    node.children.find((child) =>
      ["const", "let", "var"].includes(child.type)
    )?.type ?? "let";
  const kind: SymbolKind = declarationKind === "const" ? "constant" : "variable";
  const symbols: SymbolInfo[] = [];

  for (const declarator of declarationElements(node, ["variable_declarator"])) {
    const value =
      declarator.childForFieldName("value") ??
      declarator.childForFieldName("init");
    const signature = declarationSignature(node, declarator, source);
    const name = getNodeName(declarator);

    if (
      value &&
      (value.type === "arrow_function" ||
        value.type === "function_expression" ||
        value.type === "function")
    ) {
      symbols.push(
        createSymbolInfo(
          name,
          "function",
          declarator,
          source,
          signature,
          exported,
          parentName
        )
      );
      continue;
    }

    symbols.push(
      createSymbolInfo(
        name,
        kind,
        declarator,
        source,
        signature,
        exported,
        parentName
      )
    );
  }

  return symbols;
}

function extractConstDeclarationSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string
): SymbolInfo[] {
  const elementTypes = ["const_element", "const_spec"];
  return declarationElements(node, elementTypes).map((element) =>
    createSymbolInfo(
      getNodeName(element),
      "constant",
      element,
      source,
      declarationSignature(node, element, source),
      exported,
      parentName
    )
  );
}

function extractPropertyDeclarationSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string
): SymbolInfo[] {
  const elements = declarationElements(node, ["property_element"]);
  if (elements.length === 0) {
    return [
      createSymbolInfo(
        getNodeName(node),
        "property",
        node,
        source,
        normalizeWhitespace(node.text.replace(/\s*;\s*$/, "")),
        exported,
        parentName
      ),
    ];
  }

  return elements.map((element) =>
    createSymbolInfo(
      getNodeName(element),
      "property",
      element,
      source,
      declarationSignature(node, element, source),
      exported,
      parentName
    )
  );
}

function extractVarDeclarationSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string
): SymbolInfo[] {
  return declarationElements(node, ["var_spec"]).map((element) =>
    createSymbolInfo(
      getNodeName(element),
      "variable",
      element,
      source,
      declarationSignature(node, element, source),
      exported,
      parentName
    )
  );
}

function extractFieldSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string
): SymbolInfo[] {
  if (["field_definition", "public_field_definition"].includes(node.type)) {
    return [
      createSymbolInfo(
        getNodeName(node),
        "property",
        node,
        source,
        normalizeWhitespace(node.text.replace(/\s*;\s*$/, "")),
        exported,
        parentName
      ),
    ];
  }

  if (node.type === "field_declaration") {
    const declarators = declarationElements(node, ["variable_declarator"]);
    if (declarators.length > 0) {
      const modifiers = node.children.find((child) => child.type === "modifiers")?.text ?? "";
      const fieldKind: SymbolKind =
        modifiers.includes("static") && modifiers.includes("final")
          ? "constant"
          : "property";
      return declarators.map((element) =>
        createSymbolInfo(
          getNodeName(element),
          fieldKind,
          element,
          source,
          declarationSignature(node, element, source),
          exported,
          parentName
        )
      );
    }

    return [
      createSymbolInfo(
        getNodeName(node),
        "property",
        node,
        source,
        normalizeWhitespace(node.text.replace(/\s*;\s*$/, "")),
        exported,
        parentName
      ),
    ];
  }

  return [];
}

function extractSingleDeclarationSymbol(
  node: Parser.SyntaxNode,
  source: string,
  kind: SymbolKind,
  exported: boolean,
  parentName?: string
): SymbolInfo {
  return createSymbolInfo(
    getNodeName(node),
    kind,
    node,
    source,
    normalizeWhitespace(node.text.replace(/\s*;\s*$/, "")),
    exported,
    parentName
  );
}

function extractDeclarationSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string
): SymbolInfo[] {
  switch (node.type) {
    case "lexical_declaration":
    case "variable_declaration":
      return extractVariableDeclarationSymbols(node, source, exported, parentName);
    case "const_declaration":
      return extractConstDeclarationSymbols(node, source, exported, parentName);
    case "var_declaration":
      return extractVarDeclarationSymbols(node, source, exported, parentName);
    case "property_declaration":
      return extractPropertyDeclarationSymbols(node, source, exported, parentName);
    case "field_definition":
    case "public_field_definition":
    case "field_declaration":
      return extractFieldSymbols(node, source, exported, parentName);
    case "const_item":
      return [
        extractSingleDeclarationSymbol(
          node,
          source,
          "constant",
          exported,
          parentName
        ),
      ];
    case "static_item":
      return [
        extractSingleDeclarationSymbol(
          node,
          source,
          "variable",
          exported,
          parentName
        ),
      ];
    default:
      return [];
  }
}

function getMemberContainer(
  node: Parser.SyntaxNode,
  kind: SymbolKind
): Parser.SyntaxNode | undefined {
  if (kind === "type" && node.type === "type_declaration") {
    const typeSpec = node.children.find((child) => child.type === "type_spec");
    const structType = typeSpec?.children.find((child) => child.type === "struct_type");
    return structType?.children.find(
      (child) => child.type === "field_declaration_list"
    );
  }

  if (!["class", "struct", "trait", "impl", "type"].includes(kind)) {
    return undefined;
  }

  return (
    node.childForFieldName("body") ??
    node.childForFieldName("block") ??
    node.children.find((child) =>
      [
        "declaration_list",
        "field_declaration_list",
        "class_body",
        "block",
      ].includes(child.type)
    )
  );
}

function extractPrototypeMethodSymbol(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean
): SymbolInfo | null {
  if (node.type !== "assignment_expression") return null;

  const left = node.childForFieldName("left");
  const right = node.childForFieldName("right");
  if (
    !left ||
    !right ||
    left.type !== "member_expression" ||
    !["function_expression", "function", "arrow_function"].includes(right.type)
  ) {
    return null;
  }

  const methodNode = left.childForFieldName("property");
  const prototypeTarget = left.childForFieldName("object");
  if (
    !methodNode ||
    methodNode.type !== "property_identifier" ||
    !prototypeTarget ||
    prototypeTarget.type !== "member_expression"
  ) {
    return null;
  }

  const prototypeProperty = prototypeTarget.childForFieldName("property");
  const ownerNode = prototypeTarget.childForFieldName("object");
  if (
    !prototypeProperty ||
    prototypeProperty.text !== "prototype" ||
    !ownerNode
  ) {
    return null;
  }

  return {
    name: methodNode.text,
    kind: "method",
    lineStart: node.startPosition.row + 1,
    lineEnd: node.endPosition.row + 1,
    docComment: extractLeadingDocComment(source, node.startPosition.row + 1),
    signature: extractAssignmentSignature(node, source),
    tokens: estimateTokens(node.text),
    signatureTokens: estimateTokens(extractAssignmentSignature(node, source)),
    children: [],
    exported,
    parent: ownerNode.text,
  };
}

function extractCssSelector(node: Parser.SyntaxNode): string {
  const selectorNode = node.children.find((child) => child.type === "selectors");
  return normalizeWhitespace(selectorNode?.text ?? node.text);
}

function extractHtmlAttributeValue(
  startTag: Parser.SyntaxNode,
  attrName: string
): string | null {
  for (const child of startTag.children) {
    if (child.type !== "attribute") continue;
    const match = child.text.match(/^([^\s=]+)(?:=(['"]?)(.*?)\2)?$/);
    if (!match || match[1] !== attrName) continue;
    return match[3] ?? "";
  }
  return null;
}

function extractHtmlSymbol(
  node: Parser.SyntaxNode,
  source: string,
  parentName?: string
): SymbolInfo[] {
  const startTag = node.children.find((child) => child.type === "start_tag");
  const tagName = startTag?.children.find((child) => child.type === "tag_name")?.text;
  if (!startTag || !tagName) return [];

  let kind: SymbolKind | null = null;
  let name = "";

  if (tagName.includes("-")) {
    kind = "component";
    name = tagName;
  } else {
    const id = extractHtmlAttributeValue(startTag, "id");
    if (id) {
      kind = "element";
      name = `#${id}`;
    }
  }

  if (!kind) return [];

  const signature = normalizeWhitespace(startTag.text);
  return [
    {
      name,
      kind,
      lineStart: node.startPosition.row + 1,
      lineEnd: node.endPosition.row + 1,
      docComment: extractLeadingDocComment(source, node.startPosition.row + 1),
      signature,
      tokens: estimateTokens(node.text),
      signatureTokens: estimateTokens(signature),
      children: [],
      exported: false,
      parent: parentName,
    },
  ];
}

// ── Main parsing ───────────────────────────────────────────────────

function extractSymbols(
  node: Parser.SyntaxNode,
  source: string,
  parentName?: string,
  isExported = false
): SymbolInfo[] {
  const symbols: SymbolInfo[] = [];

  for (const child of node.children) {
    // Track exports
    let exported = isExported;
    let target = child;

    if (child.type === "export_statement" || child.type === "export_declaration") {
      exported = true;
      // The actual declaration is a child of the export
      const decl = child.children.find((c) => !wrapperTypes.has(c.type) && c.type !== "export" && c.type !== "default");
      if (decl) {
        target = decl;
      } else {
        continue;
      }
    }

    // Handle decorated definitions (Python)
    if (child.type === "decorated_definition") {
      const inner = child.children.find(
        (c) => c.type === "function_definition" || c.type === "class_definition"
      );
      if (inner) target = inner;
    }

    const kind = symbolKindMap[target.type];

    if (target.type === "rule_set") {
      const name = extractCssSelector(target);
      symbols.push({
        name,
        kind: "selector",
        lineStart: target.startPosition.row + 1,
        lineEnd: target.endPosition.row + 1,
        docComment: extractLeadingDocComment(source, target.startPosition.row + 1),
        signature: name,
        tokens: estimateTokens(target.text),
        signatureTokens: estimateTokens(name),
        children: [],
        exported,
        parent: parentName,
      });
      symbols.push(...extractSymbols(target, source, parentName, exported));
      continue;
    }

    if (target.type === "element") {
      symbols.push(...extractHtmlSymbol(target, source, parentName));
      symbols.push(...extractSymbols(target, source, parentName, exported));
      continue;
    }

    if (target.type === "expression_statement") {
      const expression = target.children.find((child) => child.type !== ";");
      if (expression) {
        const prototypeMethod = extractPrototypeMethodSymbol(
          expression,
          source,
          exported
        );
        if (prototypeMethod) {
          symbols.push(prototypeMethod);
          continue;
        }

        const assignedValue = extractAssignedValueSymbol(
          expression,
          source,
          exported,
          parentName
        );
        if (assignedValue) {
          symbols.push(assignedValue);
          continue;
        }
      }
    }

    const declarationSymbols = extractDeclarationSymbols(
      target,
      source,
      exported,
      parentName
    );
    if (declarationSymbols.length > 0) {
      symbols.push(...declarationSymbols);
      continue;
    }

    if (kind) {
      const name = getNodeName(target);
      const sig = extractSignature(target, source);
      symbols.push(
        createSymbolInfo(name, kind, target, source, sig, exported, parentName)
      );

      const bodyNode = getMemberContainer(target, kind);
      if (bodyNode && name !== "<anonymous>") {
        symbols.push(...extractSymbols(bodyNode, source, name, exported));
      }

      continue;
    }

    // Recurse into wrapper types we haven't handled
    if (wrapperTypes.has(target.type)) {
      symbols.push(...extractSymbols(target, source, parentName, exported));
      continue;
    }

    if (recursiveContainerTypes.has(target.type)) {
      symbols.push(...extractSymbols(target, source, parentName, exported));
    }
  }

  return symbols;
}

function attachChildSymbols(symbols: SymbolInfo[]): SymbolInfo[] {
  const topLevelSymbols = new Map<string, SymbolInfo>();

  for (const symbol of symbols) {
    if (!symbol.parent && !topLevelSymbols.has(symbol.name)) {
      topLevelSymbols.set(symbol.name, symbol);
    }
  }

  for (const symbol of symbols) {
    if (!symbol.parent) continue;

    const parent = topLevelSymbols.get(symbol.parent);
    if (!parent) {
      continue;
    }

    if (!parent.children.includes(symbol.name)) {
      parent.children.push(symbol.name);
    }
  }

  return symbols;
}

function stripStringQuotes(text: string): string {
  return text.replace(/^['"`]/, "").replace(/['"`]$/, "");
}

function lastQualifiedSegment(text: string): string {
  const parts = text.split(/[.\\]/).filter(Boolean);
  return parts.at(-1) ?? text;
}

function findDescendants(
  node: Parser.SyntaxNode,
  types: Set<string>
): Parser.SyntaxNode[] {
  const matches: Parser.SyntaxNode[] = [];

  for (const child of node.children) {
    if (types.has(child.type)) {
      matches.push(child);
    }
    matches.push(...findDescendants(child, types));
  }

  return matches;
}

function findEnclosingSymbol(
  symbols: SymbolInfo[],
  line: number,
  column: number
): SymbolInfo | undefined {
  let best: SymbolInfo | undefined;

  for (const symbol of symbols) {
    const startsBefore =
      line > symbol.lineStart ||
      (line === symbol.lineStart && column >= 1);
    const endsAfter =
      line < symbol.lineEnd ||
      (line === symbol.lineEnd && column >= 1);

    if (!startsBefore || !endsAfter) {
      continue;
    }

    if (!best) {
      best = symbol;
      continue;
    }

    const bestSpan = best.lineEnd - best.lineStart;
    const symbolSpan = symbol.lineEnd - symbol.lineStart;
    if (symbolSpan <= bestSpan) {
      best = symbol;
    }
  }

  return best;
}

const referenceIdentifierTypes = new Set([
  "identifier",
  "property_identifier",
  "field_identifier",
  "type_identifier",
  "variable_name",
  "package_identifier",
]);

const referenceSkipParentTypes = new Set([
  "function_declaration",
  "generator_function_declaration",
  "function_definition",
  "class_declaration",
  "class_definition",
  "method_definition",
  "method_declaration",
  "interface_declaration",
  "type_alias_declaration",
  "enum_declaration",
  "type_declaration",
  "type_spec",
  "variable_declarator",
  "lexical_declaration",
  "variable_declaration",
  "const_declaration",
  "var_declaration",
  "property_declaration",
  "field_definition",
  "public_field_definition",
  "field_declaration",
  "formal_parameter",
  "required_parameter",
  "optional_parameter",
  "parameter",
  "import_specifier",
  "import_clause",
  "named_imports",
  "namespace_use_clause",
  "export_specifier",
  "shorthand_property_identifier_pattern",
  "shorthand_property_identifier",
  "property_identifier",
]);

function shouldSkipUsageNode(node: Parser.SyntaxNode): boolean {
  if (!referenceIdentifierTypes.has(node.type)) {
    return true;
  }

  if (node.text === "prototype") {
    return true;
  }

  const parent = node.parent;
  if (!parent) {
    return false;
  }

  if (referenceSkipParentTypes.has(parent.type)) {
    return true;
  }

  if (
    parent.type === "member_expression" &&
    parent.childForFieldName("property") === node
  ) {
    return true;
  }

  let ancestor: Parser.SyntaxNode | null = parent;
  while (ancestor) {
    if (
      ancestor.type === "import_statement" ||
      ancestor.type === "import_from_statement" ||
      ancestor.type === "import_declaration" ||
      ancestor.type === "namespace_use_declaration"
    ) {
      return true;
    }
    ancestor = ancestor.parent;
  }

  return false;
}

// ── Import extraction ──────────────────────────────────────────────

function extractImports(node: Parser.SyntaxNode): ImportInfo[] {
  const imports: ImportInfo[] = [];

  function visit(current: Parser.SyntaxNode): void {
    if (
      current.type === "import_statement" ||
      current.type === "import_from_statement"
    ) {
      const sourceNode =
        current.childForFieldName("source") ??
        current.childForFieldName("module_name");
      const source = sourceNode ? stripStringQuotes(sourceNode.text) : "";
      const names: string[] = [];

      for (const child of current.children) {
        if (
          child.type === "import_clause" ||
          child.type === "named_imports" ||
          child.type === "import_specifier" ||
          child.type === "dotted_name" ||
          child.type === "aliased_import"
        ) {
          names.push(child.text);
        }
      }

      imports.push({
        source,
        names: names.length > 0 ? names : ["*"],
        line: current.startPosition.row + 1,
      });
    } else if (current.type === "export_statement") {
      const sourceNode = current.children.find((child) => child.type === "string");
      const clauseNode = current.children.find((child) => child.type === "export_clause");
      if (sourceNode && clauseNode) {
        const names = clauseNode.children
          .filter((child) => child.type === "export_specifier")
          .map((child) => child.text);
        imports.push({
          source: stripStringQuotes(sourceNode.text),
          names: names.length > 0 ? names : ["*"],
          line: current.startPosition.row + 1,
        });
      }
    } else if (current.type === "import_declaration") {
      const importSpecs = findDescendants(current, new Set(["import_spec"]));
      for (const spec of importSpecs) {
        const sourceNode = spec.children.find((child) =>
          child.type.includes("string_literal")
        );
        if (!sourceNode) continue;

        const aliasNode = spec.children.find((child) =>
          child.type === "identifier" ||
          child.type === "package_identifier" ||
          child.type === "."
        );
        imports.push({
          source: stripStringQuotes(sourceNode.text),
          names: aliasNode ? [aliasNode.text] : ["*"],
          line: spec.startPosition.row + 1,
        });
      }
    } else if (current.type === "namespace_use_declaration") {
      const clauses = findDescendants(current, new Set(["namespace_use_clause"]));
      for (const clause of clauses) {
        imports.push({
          source: clause.text,
          names: [lastQualifiedSegment(clause.text)],
          line: clause.startPosition.row + 1,
        });
      }
    }

    for (const child of current.children) {
      visit(child);
    }
  }

  visit(node);

  return imports;
}

function extractReferences(
  node: Parser.SyntaxNode,
  symbols: SymbolInfo[],
  imports: ImportInfo[]
): ReferenceInfo[] {
  const references: ReferenceInfo[] = [];

  for (const imp of imports) {
    for (const name of imp.names) {
      references.push({
        kind: "import",
        name,
        line: imp.line,
        column: 1,
        source: imp.source,
      });
    }
  }

  function visit(current: Parser.SyntaxNode): void {
    if (
      current.type === "export_statement" ||
      current.type === "export_declaration"
    ) {
      const sourceNode =
        current.childForFieldName("source") ??
        current.children.find((child) => child.type === "string");
      const source = sourceNode ? stripStringQuotes(sourceNode.text) : undefined;
      const exportNames = findDescendants(
        current,
        new Set(["export_specifier", "identifier", "property_identifier"])
      )
        .filter((child) => child.type === "export_specifier" || referenceIdentifierTypes.has(child.type))
        .map((child) =>
          child.type === "export_specifier" ? child.text : child.text
        )
        .filter(Boolean);

      const uniqueNames = exportNames.length > 0 ? exportNames : ["*"];
      for (const name of uniqueNames) {
        references.push({
          kind: "export",
          name,
          line: current.startPosition.row + 1,
          column: current.startPosition.column + 1,
          source,
        });
      }
    }

    if (!shouldSkipUsageNode(current)) {
      const line = current.startPosition.row + 1;
      const column = current.startPosition.column + 1;
      references.push({
        kind: "usage",
        name: current.text,
        line,
        column,
        contextSymbol: findEnclosingSymbol(symbols, line, column)?.name,
      });
    }

    for (const child of current.children) {
      visit(child);
    }
  }

  visit(node);

  const seen = new Set<string>();
  return references.filter((reference) => {
    const key = [
      reference.kind,
      reference.name,
      reference.line,
      reference.column,
      reference.source ?? "",
      reference.contextSymbol ?? "",
    ].join(":");
    if (seen.has(key)) {
      return false;
    }
    seen.add(key);
    return true;
  });
}

// ── Public API ─────────────────────────────────────────────────────

export async function parseFile(
  content: string,
  filePath: string
): Promise<{ symbols: SymbolInfo[]; imports: ImportInfo[]; references: ReferenceInfo[] } | null> {
  const ext = getExtension(filePath);
  const language = await getLanguage(ext);
  if (!language) {
    if (rawTextExtensions.has(ext)) {
      return { symbols: [], imports: [], references: [] };
    }
    return null;
  }

  const parser = new Parser();
  try {
    parser.setLanguage(language as Parameters<typeof parser.setLanguage>[0]);
  } catch {
    if (rawTextExtensions.has(ext)) {
      return { symbols: [], imports: [], references: [] };
    }
    return null;
  }

  const tree = parser.parse(content);
  const symbols = attachChildSymbols(extractSymbols(tree.rootNode, content));
  const imports = extractImports(tree.rootNode);
  const references = extractReferences(tree.rootNode, symbols, imports);

  return { symbols, imports, references };
}
