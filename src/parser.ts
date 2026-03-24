import Parser from "tree-sitter";
import type { SymbolInfo, SymbolKind, ImportInfo } from "./types.js";
import { estimateTokens, getExtension } from "./util.js";

// ── Language loading ───────────────────────────────────────────────

type LanguageModule = unknown;

const languageMap: Record<string, { module: string; sub?: string }> = {
  html: { module: "tree-sitter-html" },
  htm: { module: "tree-sitter-html" },
  css: { module: "tree-sitter-css/bindings/node/index.js" },
  scss: { module: "tree-sitter-scss" },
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
};

const loadedLanguages = new Map<string, LanguageModule>();

async function getLanguage(ext: string): Promise<LanguageModule | null> {
  const config = languageMap[ext];
  if (!config) return null;

  const cacheKey = `${config.module}:${config.sub ?? ""}`;
  if (loadedLanguages.has(cacheKey)) return loadedLanguages.get(cacheKey)!;

  try {
    const mod = await import(config.module);
    const lang = config.sub ? mod.default?.[config.sub] ?? mod[config.sub] : mod.default ?? mod;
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
    signature: extractAssignmentSignature(node, source),
    tokens: estimateTokens(node.text),
    signatureTokens: estimateTokens(extractAssignmentSignature(node, source)),
    children: [],
    exported,
    parent: lastQualifiedSegment(ownerNode.text),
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
      symbols.push(...extractHtmlSymbol(target, parentName));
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
      }
    }

    if (kind) {
      const name = getNodeName(target);
      const sig = extractSignature(target, source);
      const fullText = target.text;
      const lineStart = target.startPosition.row + 1; // 1-indexed
      const lineEnd = target.endPosition.row + 1;

      // Extract children (methods inside classes)
      const children: string[] = [];
      if (kind === "class" || kind === "struct" || kind === "trait" || kind === "impl") {
        const bodyNode =
          target.childForFieldName("body") ??
          target.childForFieldName("block") ??
          target.children.find((child) => child.type === "declaration_list");
        if (bodyNode) {
          for (const member of bodyNode.children) {
            const memberKind = symbolKindMap[member.type];
            if (memberKind === "method" || member.type === "method_definition" || member.type === "function_definition") {
              const memberName = getNodeName(member);
              if (memberName !== "<anonymous>") {
                children.push(memberName);

                // Also emit the method as its own symbol
                symbols.push({
                  name: memberName,
                  kind: "method",
                  lineStart: member.startPosition.row + 1,
                  lineEnd: member.endPosition.row + 1,
                  signature: extractSignature(member, source),
                  tokens: estimateTokens(member.text),
                  signatureTokens: estimateTokens(extractSignature(member, source)),
                  children: [],
                  exported,
                  parent: name,
                });
              }
            }
          }
        }
      }

      symbols.push({
        name,
        kind,
        lineStart,
        lineEnd,
        signature: sig,
        tokens: estimateTokens(fullText),
        signatureTokens: estimateTokens(sig),
        children,
        exported,
        parent: parentName,
      });

      continue;
    }

    // Handle arrow functions / function expressions assigned to variables
    if (
      target.type === "lexical_declaration" ||
      target.type === "variable_declaration"
    ) {
      for (const declarator of target.children) {
        if (declarator.type === "variable_declarator") {
          const value =
            declarator.childForFieldName("value") ??
            declarator.childForFieldName("init");
          if (
            value &&
            (value.type === "arrow_function" ||
              value.type === "function_expression" ||
              value.type === "function")
          ) {
            const varName = getNodeName(declarator);
            const sig = extractSignature(declarator, source);
            symbols.push({
              name: varName,
              kind: "function",
              lineStart: target.startPosition.row + 1,
              lineEnd: target.endPosition.row + 1,
              signature: sig,
              tokens: estimateTokens(target.text),
              signatureTokens: estimateTokens(sig),
              children: [],
              exported,
            });
          }
        }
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
      symbol.parent = undefined;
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

// ── Public API ─────────────────────────────────────────────────────

export async function parseFile(
  content: string,
  filePath: string
): Promise<{ symbols: SymbolInfo[]; imports: ImportInfo[] } | null> {
  const ext = getExtension(filePath);
  const language = await getLanguage(ext);
  if (!language) return null;

  const parser = new Parser();
  parser.setLanguage(language as Parameters<typeof parser.setLanguage>[0]);

  const tree = parser.parse(content);
  const symbols = attachChildSymbols(extractSymbols(tree.rootNode, content));
  const imports = extractImports(tree.rootNode);

  return { symbols, imports };
}
