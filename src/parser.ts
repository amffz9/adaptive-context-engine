import Parser from "tree-sitter";
import type {
  SymbolInfo,
  SymbolKind,
  ImportInfo,
  ImportBinding,
  ReferenceInfo,
} from "./types.js";
import { estimateTokens, getExtension } from "./util.js";
import { lastQualifiedSegment } from "./relevance.js";
import { stripMacros, type MacroRule } from "./macros.js";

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
  kt: { module: "@tree-sitter-grammars/tree-sitter-kotlin" },
  kts: { module: "@tree-sitter-grammars/tree-sitter-kotlin" },
  cpp: { module: "tree-sitter-cpp" },
  cc: { module: "tree-sitter-cpp" },
  cxx: { module: "tree-sitter-cpp" },
  hpp: { module: "tree-sitter-cpp" },
  hh: { module: "tree-sitter-cpp" },
  hxx: { module: "tree-sitter-cpp" },
  h: { module: "tree-sitter-cpp" },
};

const loadedLanguages = new Map<string, LanguageModule | null>();

async function getLanguage(ext: string): Promise<LanguageModule | null> {
  const config = languageMap[ext];
  if (!config) return null;

  const cacheKey = `${config.module}:${config.sub ?? ""}`;
  if (loadedLanguages.has(cacheKey)) return loadedLanguages.get(cacheKey) ?? null;

  try {
    const mod = await import(config.module);
    const lang = config.sub
      ? mod.default?.[config.sub] ?? mod[config.sub]
      : mod.default ?? mod["module.exports"] ?? mod;
    loadedLanguages.set(cacheKey, lang);
    return lang;
  } catch {
    loadedLanguages.set(cacheKey, null);
    return null;
  }
}

export function supportedExtensions(): string[] {
  return [...new Set([...Object.keys(languageMap), ...rawTextExtensions])];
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
  internal_module: "namespace", // TS `namespace X {}`
  // Rust
  function_item: "function",
  struct_item: "struct",
  impl_item: "impl",
  trait_item: "trait",
  trait_declaration: "trait", // PHP
  enum_item: "enum",
  mod_item: "namespace",
  // Go
  method_declaration: "method",
  type_declaration: "type",
  // Java (class/interface/enum/method/constructor node types are shared
  // with JS/TS/C#/Go mappings above)
  record_declaration: "class",
  annotation_type_declaration: "interface",
  compact_constructor_declaration: "method",
  enum_constant: "constant",
  // C/C++
  class_specifier: "class",
  struct_specifier: "struct",
  union_specifier: "struct",
  enum_specifier: "enum",
  namespace_definition: "namespace",
  alias_declaration: "type",
  type_definition: "type",
  preproc_def: "macro",
  preproc_function_def: "macro",
  enumerator: "constant",
  // C#
  constructor_declaration: "method",
  struct_declaration: "struct",
  namespace_declaration: "namespace",
  file_scoped_namespace_declaration: "namespace",
  // Kotlin (class_declaration is reclassified to "interface"/"enum" by
  // classifyKotlinClassDeclaration; function_declaration is upgraded to
  // "method" inside a class/interface/enum/object body — see extractSymbols)
  object_declaration: "class",
  companion_object: "class",
  secondary_constructor: "method",
  enum_entry: "constant",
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
  "source_file",
  "ambient_declaration", // TS `declare namespace X {}` / `declare module Y {}`
  // C/C++ preprocessor conditionals and linkage blocks
  "preproc_ifdef",
  "preproc_ifndef",
  "preproc_if",
  "preproc_else",
  "preproc_elif",
  "linkage_specification",
  "enum_body_declarations", // Java: extra members after `;` in an enum body
]);

const recursiveContainerTypes = new Set([
  "block",
  "media_statement",
  "supports_statement",
  "keyframes_statement",
  "element",
]);

const cPreprocessorLine = /^#\s*(include|define|undef|if|ifdef|ifndef|elif|else|endif|pragma|error|warning|line)\b/;

function isLineComment(text: string): boolean {
  if (text.startsWith("//")) {
    return true;
  }

  if (text.startsWith("#")) {
    // `#` starts a comment in Python/shell but a directive in C/C++.
    return !text.startsWith("#!") && !text.startsWith("#[") && !cPreprocessorLine.test(text);
  }

  return false;
}

// `//------`, `/////////`, `//=====`, `/*********/`: visual separators, not docs.
function isRulerComment(text: string): boolean {
  return /^(\/\/|\/\*|#)[-=*\/#~_+ ]*(\*\/)?$/.test(text) && text.length > 2;
}

// Trailing Doxygen (`int x; ///< The x coordinate.`) on the symbol's own line.
function extractTrailingDocComment(line: string | undefined): string | undefined {
  if (!line) return undefined;
  const match = line.match(/\/\/[!\/]<\s*(.*?)\s*$|\/\*[!*]<\s*(.*?)\s*\*\//);
  const text = match?.[1] ?? match?.[2];
  return text ? text.trim() : undefined;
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

    const docLines = lines
      .slice(start, end + 1)
      .filter((line) => !isRulerComment(line.trim()));
    if (docLines.length === 0) {
      return undefined;
    }

    return docLines.join("\n").trimEnd();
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
  // Kotlin's class/object/companion/enum-class bodies are unnamed children too.
  const bodyNode = node.children.find((child) =>
    ["block", "compound_statement", "declaration_list", "class_body", "enum_class_body"].includes(
      child.type
    )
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

// C/C++ declarators nest through pointer/reference/array/function wrappers
// (e.g. `int *foo(int x)` is pointer_declarator -> function_declarator ->
// identifier "foo") before reaching the actual name.
const cDeclaratorWrapperTypes = new Set([
  "pointer_declarator",
  "reference_declarator",
  "array_declarator",
  "function_declarator",
  "parenthesized_declarator",
  "init_declarator",
]);

// Leaf node types that can name a C/C++ declarator.
const cDeclaratorLeafTypes = new Set([
  "identifier",
  "field_identifier",
  "type_identifier",
  "qualified_identifier",
  "operator_name",
  "destructor_name",
  "template_function",
  "template_method",
]);

// `reference_declarator` and `parenthesized_declarator` expose their inner
// declarator as an unnamed child rather than a `declarator` field, so fall
// back to the first plausible child when the field is missing.
function innerDeclarator(node: Parser.SyntaxNode): Parser.SyntaxNode | null {
  const field = node.childForFieldName("declarator");
  if (field) return field;
  return (
    node.namedChildren.find(
      (child) => cDeclaratorWrapperTypes.has(child.type) || cDeclaratorLeafTypes.has(child.type)
    ) ?? null
  );
}

// `CALLBACK`, `STDMETHODCALLTYPE`, `WINAPI`: calling-convention / compat
// macros are conventionally ALL_CAPS.
function isMacroLikeName(text: string): boolean {
  return /^[A-Z][A-Z0-9_]*$/.test(text) && text.length > 1;
}

// When tree-sitter hits an unexpanded macro before a name
// (`HRESULT STDMETHODCALLTYPE Foo::bar(...)`), it recovers by treating the
// macro as an outer scope: `STDMETHODCALLTYPE::Foo::bar`. Drop such
// ALL_CAPS leading segments, but only from error-recovered nodes.
function cleanDeclaratorLeafName(leaf: Parser.SyntaxNode): string {
  if (leaf.type !== "qualified_identifier" || !leaf.hasError) return leaf.text;
  // The recovered text reads `MACRO Foo::bar` (whitespace, no `::`).
  const parts = leaf.text.split(/::|\s+/).filter(Boolean);
  while (parts.length > 1 && isMacroLikeName(parts[0])) parts.shift();
  return parts.join("::");
}

function unwrapDeclaratorName(node: Parser.SyntaxNode): string | null {
  if (!cDeclaratorWrapperTypes.has(node.type)) return null;
  const inner = innerDeclarator(node);
  if (!inner) return null;
  return cDeclaratorWrapperTypes.has(inner.type)
    ? unwrapDeclaratorName(inner)
    : cleanDeclaratorLeafName(inner);
}

// `enum Foo MACRO(: Int) { A, B };` parses as an enum type plus a phantom
// `init_declarator` named MACRO whose "initializer" holds the enumerators.
// Returns the enumerator-bearing initializer_list when that shape is seen.
function phantomEnumInitializer(node: Parser.SyntaxNode): Parser.SyntaxNode | null {
  if (node.type !== "declaration" || !node.hasError) return null;
  const typeNode = node.childForFieldName("type");
  if (!typeNode || typeNode.type !== "enum_specifier" || typeNode.childForFieldName("body")) {
    return null;
  }
  const declarators = node.childrenForFieldName("declarator");
  if (declarators.length !== 1 || declarators[0].type !== "init_declarator") return null;
  const init = declarators[0];
  const fn = init.childForFieldName("declarator");
  const value = init.childForFieldName("value");
  if (!fn || fn.type !== "function_declarator" || !value || value.type !== "initializer_list") {
    return null;
  }
  const fnName = fn.childForFieldName("declarator");
  return fnName && isMacroLikeName(fnName.text) ? value : null;
}

function isFunctionDeclarator(node: Parser.SyntaxNode): boolean {
  if (["pointer_declarator", "reference_declarator", "array_declarator"].includes(node.type)) {
    const inner = innerDeclarator(node);
    return inner ? isFunctionDeclarator(inner) : false;
  }
  if (node.type !== "function_declarator") return false;

  // A parenthesized inner declarator (e.g. `void (*fp)(int)`) means this
  // function_declarator describes a function-pointer variable, not a
  // named function/method.
  const inner = innerDeclarator(node);
  return inner ? inner.type !== "parenthesized_declarator" : false;
}

// Walks a declarator chain down to its naming leaf (qualified_identifier,
// identifier, ...), or null when the chain ends in something else.
function declaratorLeaf(node: Parser.SyntaxNode | null): Parser.SyntaxNode | null {
  let current = node;
  while (current && cDeclaratorWrapperTypes.has(current.type)) {
    current = innerDeclarator(current);
  }
  return current;
}

// `Widget::Widget(...)` / `Widget::~Widget()` defined out of line are the one
// case where an out-of-line definition is provably a member: the name
// repeats the innermost scope segment.
function isOutOfLineCtorOrDtor(node: Parser.SyntaxNode): boolean {
  if (node.type !== "function_definition") return false;
  const leaf = declaratorLeaf(node.childForFieldName("declarator"));
  if (!leaf || leaf.type !== "qualified_identifier") return false;

  let scope = leaf.childForFieldName("scope");
  let name = leaf.childForFieldName("name");
  while (name && name.type === "qualified_identifier") {
    scope = name.childForFieldName("scope") ?? scope;
    name = name.childForFieldName("name");
  }
  if (!scope || !name) return false;

  const scopeName = lastQualifiedSegment(scope.text).replace(/<.*$/, "");
  const memberName = name.text.replace(/^~/, "");
  return scopeName.length > 0 && scopeName === memberName;
}

const cTypeSpecifierTypes = new Set([
  "class_specifier",
  "struct_specifier",
  "union_specifier",
  "enum_specifier",
]);

// `class Foo;` / `struct Bar;` — a forward declaration, not a definition.
function isForwardDeclaration(node: Parser.SyntaxNode): boolean {
  return cTypeSpecifierTypes.has(node.type) && !node.childForFieldName("body");
}

function getNodeName(node: Parser.SyntaxNode): string {
  // Try common field names for the name
  for (const field of ["name", "declarator"]) {
    const nameNode = node.childForFieldName(field);
    if (nameNode) {
      // For variable_declarator, get the name inside it
      const inner = nameNode.childForFieldName("name");
      if (inner) return inner.text;

      return unwrapDeclaratorName(nameNode) ?? nameNode.text;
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
    docComment:
      extractLeadingDocComment(source, node.startPosition.row + 1) ??
      extractTrailingDocComment(source.split(/\r?\n/)[node.startPosition.row]),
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
  // Kotlin: `val`/`var` declarations nest their name inside a
  // variable_declaration child rather than exposing a `name` field (unlike
  // C#'s property_declaration, which this function also handles below).
  // Destructuring declarations (`val (a, b) = pair`) are not extracted.
  const kotlinVarDecl = node.children.find((child) => child.type === "variable_declaration");
  if (kotlinVarDecl) {
    const nameNode = kotlinVarDecl.children.find((child) => child.type === "identifier");
    const modifiers = node.children.find((child) => child.type === "modifiers")?.text ?? "";
    const kind: SymbolKind = modifiers.includes("const") ? "constant" : "property";
    return [
      createSymbolInfo(
        nameNode?.text ?? "<anonymous>",
        kind,
        node,
        source,
        normalizeWhitespace(node.text.replace(/\s*;\s*$/, "")),
        exported,
        parentName
      ),
    ];
  }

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

function classifyCppValueKind(name: string): SymbolKind {
  return isConstantStyleName(name) ? "constant" : "variable";
}

// C/C++ `declaration` nodes cover file/namespace-scope function
// prototypes, extern declarations, and variable declarations/definitions,
// with one or more comma-separated declarators (e.g. `int a, b;`).
function extractCppDeclarationSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string,
  containerKind?: SymbolKind
): SymbolInfo[] {
  // Constructors/destructors have no return type, so they parse as a bare
  // `declaration` rather than `field_declaration` even inside a class body.
  // (union_specifier shares the "struct" kind, so this also covers unions.)
  const isMember = containerKind === "class" || containerKind === "struct";

  return node.childrenForFieldName("declarator").map((declarator) => {
    const name = unwrapDeclaratorName(declarator) ?? declarator.text;
    const kind: SymbolKind = isFunctionDeclarator(declarator)
      ? isMember
        ? "method"
        : "function"
      : classifyCppValueKind(name);
    // Use the whole declaration for the span so doc comments and enclosing-
    // symbol attribution see the statement, not just the declarator.
    return createSymbolInfo(
      name,
      kind,
      node,
      source,
      declarationSignature(node, declarator, source),
      exported,
      parentName
    );
  });
}

// `typedef unsigned int WidgetId, *WidgetPtr;` — one `type` symbol per declarator.
function extractCppTypedefSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean,
  parentName?: string
): SymbolInfo[] {
  return node.childrenForFieldName("declarator").map((declarator) => {
    const name = unwrapDeclaratorName(declarator) ?? declarator.text;
    return createSymbolInfo(
      name,
      "type",
      node,
      source,
      normalizeWhitespace(node.text.replace(/\s*;\s*$/, "")),
      exported,
      parentName
    );
  });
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

  if (node.type === "field_declaration" || node.type === "constant_declaration") {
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

    // C/C++ field_declaration has no variable_declarator children; its own
    // declarator(s) directly name the field(s) (`int x, y;`), or an inline
    // method prototype.
    const cppDeclarators = node.childrenForFieldName("declarator");
    if (cppDeclarators.length > 1) {
      return cppDeclarators.map((declarator) =>
        createSymbolInfo(
          unwrapDeclaratorName(declarator) ?? declarator.text,
          isFunctionDeclarator(declarator) ? "method" : "property",
          node,
          source,
          declarationSignature(node, declarator, source),
          exported,
          parentName
        )
      );
    }

    const declarator = cppDeclarators[0];

    // `HRESULT STDMETHODCALLTYPE foo(int);` in a class body splits into a
    // bogus field named after the macro plus the real method; drop the field.
    if (
      node.hasError &&
      declarator &&
      declarator.type === "field_identifier" &&
      isMacroLikeName(declarator.text)
    ) {
      return [];
    }

    const fieldKind: SymbolKind = declarator && isFunctionDeclarator(declarator) ? "method" : "property";
    return [
      createSymbolInfo(
        getNodeName(node),
        fieldKind,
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
  parentName?: string,
  containerKind?: SymbolKind
): SymbolInfo[] {
  switch (node.type) {
    case "lexical_declaration":
    case "variable_declaration":
      return extractVariableDeclarationSymbols(node, source, exported, parentName);
    case "const_declaration":
      return extractConstDeclarationSymbols(node, source, exported, parentName);
    case "var_declaration":
      return extractVarDeclarationSymbols(node, source, exported, parentName);
    case "declaration":
      return extractCppDeclarationSymbols(node, source, exported, parentName, containerKind);
    case "type_definition":
      return extractCppTypedefSymbols(node, source, exported, parentName);
    case "property_declaration":
      return extractPropertyDeclarationSymbols(node, source, exported, parentName);
    case "field_definition":
    case "public_field_definition":
    case "field_declaration":
      return extractFieldSymbols(node, source, exported, parentName);
    case "constant_declaration":
      // Java interface constants: implicitly `public static final` even
      // with no modifiers written in source, so force the kind rather
      // than relying on extractFieldSymbols's modifier-text sniff.
      return extractFieldSymbols(node, source, exported, parentName).map((symbol) => ({
        ...symbol,
        kind: "constant" as SymbolKind,
      }));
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

/**
 * Go: `func (w *Widget) Mount()` → "Widget". Unwraps pointer and generic
 * receiver types so methods attach to their receiver type by name.
 */
function getGoReceiverTypeName(node: Parser.SyntaxNode): string | undefined {
  const receiver = node.childForFieldName("receiver");
  if (!receiver) return undefined;
  const param = receiver.namedChildren.find((c) => c.type === "parameter_declaration");
  let typeNode = param?.childForFieldName("type") ?? undefined;
  while (typeNode && (typeNode.type === "pointer_type" || typeNode.type === "generic_type")) {
    typeNode =
      typeNode.childForFieldName("type") ??
      typeNode.namedChildren.find((c) => c.type === "type_identifier" || c.type === "generic_type" || c.type === "pointer_type") ??
      undefined;
  }
  if (!typeNode) return undefined;
  if (typeNode.type === "type_identifier") return typeNode.text;
  const inner = typeNode.descendantsOfType("type_identifier")[0];
  return inner?.text;
}

/**
 * Kotlin's `class_declaration` node type covers plain classes, interfaces,
 * and `enum class` alike — unlike every other grammar in this file, which
 * gives interfaces/enums their own node type. An `interface` keyword is a
 * bare unnamed child; `enum` shows up as a `class_modifier` under `modifiers`.
 * Everything else (data/sealed/abstract/inner/annotation classes) stays "class".
 */
function classifyKotlinClassDeclaration(node: Parser.SyntaxNode): SymbolKind {
  if (node.children.some((child) => child.type === "interface")) {
    return "interface";
  }
  const modifiers = node.children.find((child) => child.type === "modifiers");
  if (modifiers?.children.some((child) => child.type === "class_modifier" && child.text === "enum")) {
    return "enum";
  }
  return "class";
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

  if (
    !["class", "struct", "trait", "impl", "type", "namespace", "enum", "interface"].includes(kind)
  ) {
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
        "enum_class_body", // Kotlin `enum class`
        "block",
        "statement_block",
      ].includes(child.type)
    )
  );
}

/**
 * `Owner.prototype.method = function () {}`, including chains that assign one
 * function to several prototypes: `A.prototype.$q = B.prototype.$q = B.prototype.query = function () {}`.
 * Each link becomes a method on its own owner, sharing the statement's lines.
 */
function extractPrototypeMethodSymbols(
  node: Parser.SyntaxNode,
  source: string,
  exported: boolean
): SymbolInfo[] {
  if (node.type !== "assignment_expression") return [];

  const targets: Parser.SyntaxNode[] = [];
  let current: Parser.SyntaxNode = node;
  while (current.type === "assignment_expression") {
    const left = current.childForFieldName("left");
    const right = current.childForFieldName("right");
    if (!left || !right) return [];
    targets.push(left);
    current = right;
  }
  if (!["function_expression", "function", "arrow_function"].includes(current.type)) {
    return [];
  }

  const body = current.childForFieldName("body");
  const signature = body
    ? normalizeWhitespace(
      source.slice(node.startIndex, body.startIndex).trim().replace(/\s*=>\s*$/, "")
    )
    : extractAssignmentSignature(node, source);
  const symbols: SymbolInfo[] = [];
  for (const left of targets) {
    if (left.type !== "member_expression") return [];
    const methodNode = left.childForFieldName("property");
    const prototypeTarget = left.childForFieldName("object");
    if (
      !methodNode ||
      methodNode.type !== "property_identifier" ||
      !prototypeTarget ||
      prototypeTarget.type !== "member_expression"
    ) {
      return [];
    }

    const prototypeProperty = prototypeTarget.childForFieldName("property");
    const ownerNode = prototypeTarget.childForFieldName("object");
    if (
      !prototypeProperty ||
      prototypeProperty.text !== "prototype" ||
      !ownerNode
    ) {
      return [];
    }

    symbols.push({
      name: methodNode.text,
      kind: "method",
      lineStart: node.startPosition.row + 1,
      lineEnd: node.endPosition.row + 1,
      docComment: extractLeadingDocComment(source, node.startPosition.row + 1),
      signature,
      tokens: estimateTokens(node.text),
      signatureTokens: estimateTokens(signature),
      children: [],
      exported,
      parent: ownerNode.text,
    });
  }
  return symbols;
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

const guardedBlockTypes = new Set(["statement_block", "compound_statement", "block"]);
const guardedDefinitionKinds = new Set<SymbolKind>(["function", "method", "class", "interface", "trait"]);

/** The bodies of an `if`, its `else`, and any `else if` chain. */
function guardedBlocks(node: Parser.SyntaxNode): Parser.SyntaxNode[] {
  const blocks: Parser.SyntaxNode[] = [];
  for (const child of node.namedChildren) {
    if (guardedBlockTypes.has(child.type)) {
      blocks.push(child);
    } else if (["else_clause", "else_if_clause", "if_statement"].includes(child.type)) {
      blocks.push(...guardedBlocks(child));
    }
  }
  return blocks;
}

function extractSymbols(
  node: Parser.SyntaxNode,
  source: string,
  parentName?: string,
  isExported = false,
  containerKind?: SymbolKind
): SymbolInfo[] {
  const symbols: SymbolInfo[] = [];
  // C# `namespace A.B;` (file-scoped) owns every sibling that follows it.
  let effectiveParent = parentName;

  for (const child of node.children) {
    // Track exports
    let exported = isExported;
    let target = child;
    const parentName = effectiveParent;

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

    // Guarded definitions: `if (!X.prototype.y) { X.prototype.y = function () {} }`
    // and PHP's `if (!function_exists('f')) { function f() {} }`. Only
    // definitions come out of the block, never its local variables.
    if (child.type === "if_statement") {
      for (const block of guardedBlocks(child)) {
        symbols.push(
          ...extractSymbols(block, source, parentName, exported, containerKind).filter((symbol) =>
            guardedDefinitionKinds.has(symbol.kind)
          )
        );
      }
      continue;
    }

    // Handle decorated definitions (Python)
    if (child.type === "decorated_definition") {
      const inner = child.children.find(
        (c) => c.type === "function_definition" || c.type === "class_definition"
      );
      if (inner) target = inner;
    }

    // Handle template declarations (C++) — unwrap to the templated
    // function/class/struct/union/declaration.
    if (child.type === "template_declaration") {
      const inner = child.children.find((c) =>
        [
          "function_definition",
          "class_specifier",
          "struct_specifier",
          "union_specifier",
          "declaration",
          "alias_declaration",
        ].includes(c.type)
      );
      if (inner) target = inner;
    }

    // C++ classes/structs/unions/enums at statement scope are wrapped in a
    // bare `declaration` node (e.g. `class Foo { ... };`); unwrap to the
    // type itself so it flows through the generic symbol/member-container
    // path below instead of the value-declaration path.
    // The same applies to `field_declaration` inside a class body, so nested
    // `struct Bounds { ... };` / `class Inner { ... };` become real types.
    if (target.type === "declaration" || target.type === "field_declaration") {
      const typeNode = target.childForFieldName("type");
      if (
        target.childrenForFieldName("declarator").length === 0 &&
        typeNode &&
        cTypeSpecifierTypes.has(typeNode.type) &&
        typeNode.childForFieldName("body")
      ) {
        target = typeNode;
      }
    }

    // `class Foo;` forward declarations define nothing.
    if (isForwardDeclaration(target)) {
      continue;
    }

    // Salvage `enum Foo MACRO(...) { A, B };` — emit the enum and its
    // enumerators instead of a phantom function named after the macro.
    const phantomInit = phantomEnumInitializer(target);
    if (phantomInit) {
      const enumNode = target.childForFieldName("type")!;
      const enumName = getNodeName(enumNode);
      const signature = normalizeWhitespace(
        source.slice(target.startIndex, phantomInit.startIndex).replace(/\s*=?\s*$/, "")
      );
      symbols.push(createSymbolInfo(enumName, "enum", target, source, signature, exported, parentName));
      if (enumName !== "<anonymous>") {
        for (const entry of phantomInit.namedChildren) {
          const nameNode = entry.type === "assignment_expression" ? entry.childForFieldName("left") : entry;
          if (!nameNode || nameNode.type !== "identifier") continue;
          symbols.push(
            createSymbolInfo(
              nameNode.text,
              "constant",
              entry,
              source,
              normalizeWhitespace(entry.text),
              exported,
              enumName
            )
          );
        }
      }
      continue;
    }

    let kind = symbolKindMap[target.type];

    // C++ member functions defined inline in a class body (including
    // templates) are methods, as are out-of-line ctors/dtors.
    if (
      target.type === "function_definition" &&
      ((containerKind === "class" || containerKind === "struct") ||
        isOutOfLineCtorOrDtor(target))
    ) {
      kind = "method";
    }

    // Kotlin: one node type covers class/interface/enum class; re-derive
    // from the node's own shape. `fun` inside a class/interface/enum/object
    // body is a method, not a free function.
    if (target.type === "class_declaration") {
      kind = classifyKotlinClassDeclaration(target);
    }
    if (
      target.type === "function_declaration" &&
      containerKind &&
      ["class", "interface", "enum"].includes(containerKind)
    ) {
      kind = "method";
    }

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
        const prototypeMethods = extractPrototypeMethodSymbols(
          expression,
          source,
          exported
        );
        if (prototypeMethods.length > 0) {
          symbols.push(...prototypeMethods);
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

        // TS `namespace X { ... }` parses as expression_statement → internal_module.
        if (expression.type === "internal_module") {
          target = expression;
          kind = "namespace";
        }
      }
    }

    // TS `module X { ... }` is a namespace; `declare module "pkg" { ... }`
    // (string name) is an ambient declaration that defines nothing here.
    // Python's root node is also `module` but has no name → stays a wrapper.
    if (target.type === "module") {
      const nameNode = target.childForFieldName("name");
      if (nameNode?.type === "string") {
        continue;
      }
      if (nameNode) {
        kind = "namespace";
      } else {
        symbols.push(...extractSymbols(target, source, parentName, exported, containerKind));
        continue;
      }
    }

    // Rust `mod foo;` is a forward declaration, not a definition.
    if (target.type === "mod_item" && !target.childForFieldName("body")) {
      continue;
    }

    const declarationSymbols = extractDeclarationSymbols(
      target,
      source,
      exported,
      parentName,
      containerKind
    );
    if (declarationSymbols.length > 0) {
      symbols.push(...declarationSymbols);
      continue;
    }

    if (kind) {
      // Dotted namespace names (C# `namespace A.B`, TS `module A.B`) keep
      // their full path; getNodeName would drill into the last segment.
      const namespaceNameNode =
        kind === "namespace" ? target.childForFieldName("name") : null;
      const name =
        namespaceNameNode &&
        ["qualified_name", "nested_identifier"].includes(namespaceNameNode.type)
          ? normalizeWhitespace(namespaceNameNode.text)
          : // Kotlin: an unnamed `companion object { ... }` is the class's
            // "Companion" member at runtime; an unnamed `constructor(...)`
            // (secondary constructor) conventionally shares its class's name.
            target.type === "companion_object" && !target.childForFieldName("name")
            ? "Companion"
            : target.type === "secondary_constructor"
              ? parentName ?? "<anonymous>"
              : getNodeName(target);
      const sig =
        target.type === "enumerator"
          ? normalizeWhitespace(target.text)
          : extractSignature(target, source);
      const owner =
        target.type === "method_declaration"
          ? getGoReceiverTypeName(target) ?? parentName
          : parentName;
      symbols.push(
        createSymbolInfo(name, kind, target, source, sig, exported, owner)
      );

      if (target.type === "file_scoped_namespace_declaration" && name !== "<anonymous>") {
        effectiveParent = name;
        continue;
      }

      const bodyNode = getMemberContainer(target, kind);
      if (bodyNode && name !== "<anonymous>") {
        symbols.push(...extractSymbols(bodyNode, source, name, exported, kind));
      }

      continue;
    }

    // Recurse into wrapper types we haven't handled
    if (wrapperTypes.has(target.type)) {
      symbols.push(...extractSymbols(target, source, parentName, exported, containerKind));
      continue;
    }

    if (recursiveContainerTypes.has(target.type)) {
      symbols.push(...extractSymbols(target, source, parentName, exported, containerKind));
    }
  }

  return symbols;
}

function attachChildSymbols(symbols: SymbolInfo[]): SymbolInfo[] {
  // Any symbol can own members (a class nested in a namespace, a struct
  // nested in a class), so index every symbol by name — first one wins, which
  // keeps a class ahead of its same-named constructor.
  const ownersByName = new Map<string, SymbolInfo>();

  for (const symbol of symbols) {
    if (!ownersByName.has(symbol.name)) {
      ownersByName.set(symbol.name, symbol);
    }
  }

  for (const symbol of symbols) {
    if (!symbol.parent) continue;

    const parent = ownersByName.get(symbol.parent);
    if (!parent || parent === symbol) {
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

function stripIncludeDelimiters(text: string): string {
  return text.replace(/^["<]/, "").replace(/[">]$/, "");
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
  "namespace_identifier",
  "function_name",
]);

// Parent node type -> field name that holds the member/property side of a
// member access (`obj.method`, `p->field`, `$this->prop`, ...).
const memberAccessFields: Record<string, string> = {
  member_expression: "property", // JS/TS
  field_expression: "field", // C/C++/Rust
  attribute: "attribute", // Python
  member_access_expression: "name", // C#, PHP
  selector_expression: "field", // Go
  member_call_expression: "name", // PHP
  scoped_call_expression: "name", // PHP `Foo::bar()`
};

// `Foo::bar()` — the `name` side of a qualified identifier whose chain is
// the callee of a call expression.
function isQualifiedCallName(node: Parser.SyntaxNode): boolean {
  const parent = node.parent;
  if (!parent || parent.type !== "qualified_identifier") return false;
  if (parent.childForFieldName("name")?.id !== node.id) return false;
  let chainTop: Parser.SyntaxNode = parent;
  while (chainTop.parent && chainTop.parent.type === "qualified_identifier") {
    chainTop = chainTop.parent;
  }
  const call = chainTop.parent;
  return (
    !!call &&
    call.type === "call_expression" &&
    call.childForFieldName("function")?.id === chainTop.id
  );
}

// Returns "member" when `node` is the member/property side of a member
// access or scoped call; null otherwise.
function memberAccessRole(
  node: Parser.SyntaxNode,
  parent: Parser.SyntaxNode | null = node.parent
): "member" | null {
  if (!parent) return null;
  if (node.type === "name") {
    // PHP: bare `name` nodes are not usages, only member/scoped positions.
    if (
      ["member_call_expression", "member_access_expression", "scoped_call_expression"].includes(
        parent.type
      ) &&
      parent.childForFieldName("name")?.id === node.id
    ) {
      return "member";
    }
    return null;
  }
  if (!referenceIdentifierTypes.has(node.type)) return null;
  if (node.text === "prototype") return null;
  const field = memberAccessFields[parent.type];
  if (field && parent.childForFieldName(field)?.id === node.id) {
    return "member";
  }
  if (isQualifiedCallName(node) && !isPartOfDefinitionName(node)) {
    return "member";
  }
  return null;
}

const referenceSkipParentTypes = new Set([
  "import_specifier",
  "import_clause",
  "named_imports",
  "namespace_use_clause",
  "export_specifier",
  "shorthand_property_identifier_pattern",
  "shorthand_property_identifier",
  "property_identifier",
  // C/C++
  "declaration",
  "function_declarator",
  "pointer_declarator",
  "reference_declarator",
  "array_declarator",
  "init_declarator",
  "class_specifier",
  "struct_specifier",
  "union_specifier",
  "enum_specifier",
  "namespace_definition",
  "alias_declaration",
  "type_definition",
  "enumerator",
  "preproc_def",
  "preproc_function_def",
  "type_parameter_declaration",
  "template_parameter_list",
  "destructor_name",
  "operator_name",
]);

// `void Widget::draw()` — the identifiers inside the definition's own
// qualified name are not usages. Walk up through the qualified/template
// wrappers and check whether the chain is the declarator of a definition.
function isPartOfDefinitionName(node: Parser.SyntaxNode): boolean {
  let chainTop: Parser.SyntaxNode = node;
  let current: Parser.SyntaxNode | null = node.parent;
  while (
    current &&
    ["qualified_identifier", "template_function", "template_method", "destructor_name"].includes(
      current.type
    )
  ) {
    chainTop = current;
    current = current.parent;
  }
  if (!current || chainTop === node) return false;

  // Only the *declarator* side counts; `ui::Widget w;` names a type in the
  // `type` field and is a real usage.
  if (cDeclaratorWrapperTypes.has(current.type)) {
    return innerDeclarator(current)?.id === chainTop.id;
  }
  if (["function_definition", "declaration", "field_declaration"].includes(current.type)) {
    return current.childrenForFieldName("declarator").some((child) => child.id === chainTop.id);
  }
  return false;
}

const namedDeclarationTypes = new Set([
  "function_declaration",
  "generator_function_declaration",
  "function_definition",
  "class_declaration",
  "class_definition",
  "record_declaration",
  "method_definition",
  "method_declaration",
  "interface_declaration",
  "type_alias_declaration",
  "enum_declaration",
  "type_declaration",
  "type_spec",
  "variable_declarator",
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
  "parameter_declaration",
  "optional_parameter_declaration",
  // Rust declarations whose name nodes are not covered by the shared grammar names.
  "mod_item",
  "struct_item",
  "enum_item",
  "union_item",
  "trait_item",
  "trait_declaration",
  "function_item",
  "type_item",
  "const_item",
  "static_item",
  "macro_definition",
  "associated_type",
  "function_signature_item",
  "enum_variant",
  // Java/C# enum members, namespaces, and SCSS callable definitions.
  "enum_constant",
  "enum_member_declaration",
  "namespace_declaration",
  "file_scoped_namespace_declaration",
  "mixin_statement",
  "function_statement",
]);

function childIsDeclarationName(
  parent: Parser.SyntaxNode,
  child: Parser.SyntaxNode,
  inherited: boolean
): boolean {
  if (inherited) return true;
  if (["package_clause", "package_declaration"].includes(parent.type)) return true;

  // Static CSS selector names are declarations. Interpolations remain live so
  // variables and function calls inside dynamic SCSS selectors are retained.
  if (["class_name", "id_name", "tag_name"].includes(parent.type)) {
    return child.type === "identifier";
  }

  if (parent.type === "type_parameter") {
    const name = parent.childForFieldName("name") ?? parent.namedChildren[0];
    return name?.id === child.id;
  }
  if (parent.type === "let_declaration") {
    return parent.childForFieldName("pattern")?.id === child.id;
  }
  if (!namedDeclarationTypes.has(parent.type)) return false;
  return [
    ...parent.childrenForFieldName("name"),
    ...parent.childrenForFieldName("pattern"),
  ].some((name) => name.id === child.id);
}

function shouldSkipUsageNode(
  node: Parser.SyntaxNode,
  parent: Parser.SyntaxNode | null = node.parent,
  inImport = false,
  inDeclarationName = false
): boolean {
  if (!referenceIdentifierTypes.has(node.type)) {
    return true;
  }

  if (node.text === "prototype") {
    return true;
  }

  if (!parent) {
    return false;
  }

  if (referenceSkipParentTypes.has(parent.type)) {
    return true;
  }

  if (isPartOfDefinitionName(node)) {
    return true;
  }

  return inImport || inDeclarationName;
}

// ── Import and reference extraction ───────────────────────────────

const importNodeTypes = new Set([
  "import_statement",
  "import_from_statement",
  "import_declaration",
  "namespace_use_declaration",
]);

function bindingAt(
  node: Parser.SyntaxNode,
  importedName: string,
  localName: string,
  kind: ImportBinding["kind"],
  typeOnly = false,
  localNode: Parser.SyntaxNode = node
): ImportBinding {
  return {
    importedName,
    localName,
    line: node.startPosition.row + 1,
    column: node.startPosition.column + 1,
    ...(localNode.id !== node.id
      ? {
          localLine: localNode.startPosition.row + 1,
          localColumn: localNode.startPosition.column + 1,
        }
      : {}),
    kind,
    ...(typeOnly ? { typeOnly: true } : {}),
  };
}

function uniqueBindingNames(bindings: ImportBinding[]): string[] {
  return [...new Set(bindings.flatMap(({ importedName, localName }) => [importedName, localName]))];
}

function bindingName(node: Parser.SyntaxNode): string {
  return node.type === "string" ? stripStringQuotes(node.text) : node.text;
}

function extractJsImportBindings(current: Parser.SyntaxNode): ImportBinding[] {
  const clause = current.children.find((child) => child.type === "import_clause");
  if (!clause) return [bindingAt(current, "*", "*", "side-effect")];

  const declarationTypeOnly = /^import\s+type\b/.test(current.text);
  const bindings: ImportBinding[] = [];
  for (const child of clause.children) {
    if (child.type === "identifier") {
      bindings.push(
        bindingAt(
          child,
          "default",
          child.text,
          "default",
          declarationTypeOnly
        )
      );
    } else if (child.type === "namespace_import") {
      const local = child.children.find((candidate) => candidate.type === "identifier");
      if (local) bindings.push(bindingAt(local, "*", local.text, "namespace", declarationTypeOnly));
    } else if (child.type === "named_imports") {
      for (const specifier of child.children) {
        if (specifier.type !== "import_specifier") continue;
        const imported = specifier.childForFieldName("name");
        if (!imported) continue;
        const local = specifier.childForFieldName("alias") ?? imported;
        const typeOnly =
          declarationTypeOnly || specifier.children.some((node) => !node.isNamed && node.type === "type");
        bindings.push(
          bindingAt(imported, bindingName(imported), bindingName(local), "named", typeOnly, local)
        );
      }
    }
  }
  return bindings;
}

function extractJsReexportBindings(current: Parser.SyntaxNode): ImportBinding[] {
  const clause = current.children.find((child) => child.type === "export_clause");
  if (!clause) return [];
  const declarationTypeOnly = /^export\s+type\b/.test(current.text);
  const bindings: ImportBinding[] = [];
  for (const specifier of clause.children) {
    if (specifier.type !== "export_specifier") continue;
    const imported = specifier.childForFieldName("name");
    if (!imported) continue;
    const exported = specifier.childForFieldName("alias") ?? imported;
    const typeOnly =
      declarationTypeOnly || specifier.children.some((node) => !node.isNamed && node.type === "type");
    bindings.push(
      bindingAt(imported, bindingName(imported), bindingName(exported), "named", typeOnly, exported)
    );
  }
  return bindings;
}

function addImportReferences(references: ReferenceInfo[], imp: ImportInfo): void {
  if (imp.bindings) {
    for (const binding of imp.bindings) {
      const seenLocations = new Set<string>();
      for (const [name, line, column] of [
        [binding.importedName, binding.line, binding.column] as const,
        [
          binding.localName,
          binding.localLine ?? binding.line,
          binding.localColumn ?? binding.column,
        ] as const,
      ]) {
        const key = `${name}:${line}:${column}`;
        if (seenLocations.has(key)) continue;
        seenLocations.add(key);
        references.push({
          kind: "import",
          name,
          line,
          column,
          source: imp.source,
        });
      }
    }
    return;
  }
  for (const name of imp.names) {
    references.push({ kind: "import", name, line: imp.line, column: 1, source: imp.source });
  }
}

function extractImportsAndReferences(
  node: Parser.SyntaxNode,
  symbols: SymbolInfo[]
): { imports: ImportInfo[]; references: ReferenceInfo[] } {
  const imports: ImportInfo[] = [];
  const references: ReferenceInfo[] = [];

  function recordImport(imp: ImportInfo): void {
    imports.push(imp);
    addImportReferences(references, imp);
  }

  function visit(
    current: Parser.SyntaxNode,
    parent: Parser.SyntaxNode | null,
    inImport: boolean,
    inDeclarationName: boolean
  ): void {
    const currentType = current.type;
    const sourceReexport =
      currentType === "export_statement" &&
      !!(current.childForFieldName("source") ?? current.children.find((child) => child.type === "string"));
    const childInImport = inImport || importNodeTypes.has(currentType) || sourceReexport;

    if (currentType === "import_statement" || currentType === "import_from_statement") {
      const sourceNode =
        current.childForFieldName("source") ?? current.childForFieldName("module_name");
      const source = sourceNode ? stripStringQuotes(sourceNode.text) : "";
      if (currentType === "import_statement" && sourceNode?.type === "string") {
        const bindings = extractJsImportBindings(current);
        recordImport({
          source,
          names: uniqueBindingNames(bindings),
          line: current.startPosition.row + 1,
          bindings,
        });
      } else if (currentType === "import_from_statement") {
        const importedNodes = current.childrenForFieldName("name");
        const wildcard = current.namedChildren.find((child) => child.type === "wildcard_import");
        const bindings = (wildcard ? [wildcard] : importedNodes).map((entry) => {
          if (entry.type === "wildcard_import") {
            return bindingAt(entry, "*", "*", "namespace");
          }
          const importedNode = entry.childForFieldName("name") ?? entry;
          const localNode = entry.childForFieldName("alias") ?? importedNode;
          return bindingAt(
            importedNode,
            importedNode.text,
            localNode.text,
            "other",
            false,
            localNode
          );
        });
        recordImport({
          source,
          names: uniqueBindingNames(bindings),
          line: current.startPosition.row + 1,
          bindings,
        });
      } else if (currentType === "import_statement") {
        for (const entry of current.childrenForFieldName("name")) {
          const importedNode = entry.childForFieldName("name") ?? entry;
          const localNode = entry.childForFieldName("alias");
          const importedName = importedNode.text;
          const localName = localNode?.text ?? importedName.split(".")[0];
          const bindings = [
            bindingAt(
              importedNode,
              importedName,
              localName,
              "other",
              false,
              localNode ?? importedNode
            ),
          ];
          recordImport({
            source: importedName,
            names: uniqueBindingNames(bindings),
            line: entry.startPosition.row + 1,
            bindings,
          });
        }
      } else {
        const names = current.children
          .filter((child) =>
            ["import_clause", "named_imports", "import_specifier", "dotted_name", "aliased_import"].includes(
              child.type
            )
          )
          .map((child) => child.text);
        recordImport({
          source,
          names: names.length > 0 ? names : ["*"],
          line: current.startPosition.row + 1,
        });
      }
    } else if (currentType === "export_statement") {
      const sourceNode = current.children.find((child) => child.type === "string");
      const clauseNode = current.children.find((child) => child.type === "export_clause");
      if (sourceNode) {
        const bindings = extractJsReexportBindings(current);
        const namespaceExport = current.children.find((child) => child.type === "namespace_export");
        const namespaceName = namespaceExport?.children.find((child) => child.type === "identifier");
        if (!clauseNode) {
          bindings.push(
            namespaceName
              ? bindingAt(namespaceName, "*", namespaceName.text, "namespace")
              : bindingAt(current, "*", "*", "namespace")
          );
        }
        recordImport({
          source: stripStringQuotes(sourceNode.text),
          names: bindings.length > 0 ? uniqueBindingNames(bindings) : ["*"],
          line: current.startPosition.row + 1,
          bindings,
        });
      }
    } else if (currentType === "import_declaration") {
      const specs = findDescendants(current, new Set(["import_spec"]));
      for (const spec of specs) {
        const sourceNode = spec.children.find((child) => child.type.includes("string_literal"));
        if (!sourceNode) continue;
        const aliasNode = spec.childForFieldName("name") ?? spec.children.find((child) => child.type === ".");
        const source = stripStringQuotes(sourceNode.text);
        const lookupName = aliasNode?.text ?? source.split("/").at(-1) ?? source;
        const locationNode =
          aliasNode ??
          sourceNode.namedChildren.find((child) => child.type.includes("string_literal_content")) ??
          sourceNode;
        const bindings = [bindingAt(locationNode, lookupName, lookupName, "other")];
        recordImport({
          source,
          names: [lookupName],
          line: spec.startPosition.row + 1,
          bindings,
        });
      }
      if (specs.length === 0) {
        const importedNode = current.namedChildren.find(
          (child) => child.type === "scoped_identifier"
        );
        if (importedNode) {
          const wildcard = current.namedChildren.find((child) => child.type === "asterisk");
          const nameNode = wildcard ?? importedNode.childForFieldName("name") ?? importedNode;
          const importedName = wildcard ? "*" : lastQualifiedSegment(importedNode.text);
          const bindings = [
            bindingAt(
              nameNode,
              importedName,
              importedName,
              wildcard ? "namespace" : "other"
            ),
          ];
          recordImport({
            source: importedNode.text,
            names: uniqueBindingNames(bindings),
            line: current.startPosition.row + 1,
            bindings,
          });
        }
      }
    } else if (currentType === "import") {
      // Kotlin: `import java.util.List` / `import kotlin.collections.*` /
      // `import kotlin.math.PI as Pi` — path is an identifier or
      // qualified_identifier child; wildcard is a sibling `*` token; an
      // alias is the identifier immediately after an `as` token (found by
      // position, since the alias is also plain `identifier` like a
      // single-segment path would be).
      const children = current.children;
      const asIndex = children.findIndex((child) => child.type === "as");
      const aliasNode = asIndex !== -1 ? children[asIndex + 1] : undefined;
      const pathNode = children.find(
        (child) =>
          (child.type === "identifier" || child.type === "qualified_identifier") &&
          child !== aliasNode
      );
      if (pathNode) {
        const wildcard = children.find((child) => child.type === "*");
        const importedName = wildcard ? "*" : lastQualifiedSegment(pathNode.text);
        const localName = aliasNode?.text ?? importedName;
        const bindings = [
          bindingAt(
            wildcard ?? pathNode,
            importedName,
            localName,
            wildcard ? "namespace" : "other",
            false,
            aliasNode ?? wildcard ?? pathNode
          ),
        ];
        recordImport({
          source: pathNode.text,
          names: [localName],
          line: current.startPosition.row + 1,
          bindings,
        });
      }
    } else if (currentType === "namespace_use_declaration") {
      const group = current.childForFieldName("body");
      const groupPrefix = group
        ? current.namedChildren.find((child) => child.type === "namespace_name")?.text
        : undefined;
      for (const clause of findDescendants(current, new Set(["namespace_use_clause"]))) {
        const aliasNode = clause.childForFieldName("alias");
        const importedNode = clause.namedChildren.find((child) => child.id !== aliasNode?.id);
        if (!importedNode) continue;
        const importedLeaf = importedNode.type === "name"
          ? importedNode
          : findDescendants(importedNode, new Set(["name"])).at(-1) ?? importedNode;
        const importedName = lastQualifiedSegment(importedNode.text);
        const localName = aliasNode?.text ?? importedName;
        const source = groupPrefix
          ? `${groupPrefix}\\${importedNode.text}`
          : importedNode.text;
        const bindings = [
          bindingAt(
            importedLeaf,
            importedName,
            localName,
            "named",
            false,
            aliasNode ?? importedLeaf
          ),
        ];
        recordImport({
          source,
          names: uniqueBindingNames(bindings),
          line: clause.startPosition.row + 1,
          bindings,
        });
      }
    } else if (currentType === "preproc_include") {
      const pathNode = current.childForFieldName("path");
      if (pathNode) {
        recordImport({
          source: stripIncludeDelimiters(pathNode.text),
          names: ["*"],
          line: current.startPosition.row + 1,
        });
      }
    }

    if (currentType === "export_statement" || currentType === "export_declaration") {
      const sourceNode =
        current.childForFieldName("source") ??
        current.children.find((child) => child.type === "string");
      const source = sourceNode ? stripStringQuotes(sourceNode.text) : undefined;
      const bindings = extractJsReexportBindings(current);
      const exportNames = bindings.length > 0
        ? uniqueBindingNames(bindings)
        : findDescendants(current, new Set(["identifier", "property_identifier"]))
            .map((child) => child.text)
            .filter(Boolean);
      for (const name of exportNames.length > 0 ? exportNames : ["*"]) {
        references.push({
          kind: "export",
          name,
          line: current.startPosition.row + 1,
          column: current.startPosition.column + 1,
          source,
        });
      }
    }

    // PHP uses `name` rather than `identifier` for global call targets. Record
    // only the direct function field, so definition names and the descendants
    // of qualified callees never become duplicate usages.
    const phpCall =
      parent?.type === "function_call_expression" &&
      parent.childForFieldName("function")?.id === current.id &&
      ["name", "qualified_name", "relative_name"].includes(currentType);
    const memberRole = !childInImport && !inDeclarationName
      ? memberAccessRole(current, parent)
      : null;
    if (
      phpCall ||
      memberRole ||
      !shouldSkipUsageNode(current, parent, childInImport, inDeclarationName)
    ) {
      const line = current.startPosition.row + 1;
      const column = current.startPosition.column + 1;
      references.push({
        kind: memberRole ?? "usage",
        name: current.text,
        line,
        column,
        contextSymbol: findEnclosingSymbol(symbols, line, column)?.name,
      });
    }

    for (const child of current.children) {
      visit(
        child,
        current,
        childInImport,
        childIsDeclarationName(current, child, inDeclarationName)
      );
    }
  }

  visit(node, null, false, false);

  const seen = new Set<string>();
  const dedupedReferences = references.filter((reference) => {
    const key = [
      reference.kind,
      reference.name,
      reference.line,
      reference.column,
      reference.source ?? "",
      reference.contextSymbol ?? "",
    ].join(":");
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
  return { imports, references: dedupedReferences };
}

// ── Public API ─────────────────────────────────────────────────────

export interface ParseOptions {
  // C/C++ macros to blank out before parsing (see src/macros.ts).
  macroRules?: MacroRule[];
}

const cFamilyExtensions = new Set(["c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx"]);

// A signature is a one-line summary for search results and L1 reads. Some
// extractors take a declaration's whole text, which for `var X = (() => {...})()`
// is the entire module. Callables keep room for long parameter lists; values
// keep only the start of their initializer. The full text stays in the source.
const CALLABLE_SIGNATURE_MAX_CHARS = 1000;
const VALUE_SIGNATURE_MAX_CHARS = 200;
const callableKinds = new Set<SymbolKind>(["function", "method", "class", "interface"]);

function capSignature(symbol: SymbolInfo): SymbolInfo {
  const max = callableKinds.has(symbol.kind) ? CALLABLE_SIGNATURE_MAX_CHARS : VALUE_SIGNATURE_MAX_CHARS;
  if (symbol.signature.length <= max) return symbol;
  const signature = `${symbol.signature.slice(0, max).trimEnd()} …`;
  return { ...symbol, signature, signatureTokens: estimateTokens(signature) };
}

export async function parseFile(
  rawContent: string,
  filePath: string,
  options: ParseOptions = {}
): Promise<{ symbols: SymbolInfo[]; imports: ImportInfo[]; references: ReferenceInfo[] } | null> {
  const ext = getExtension(filePath);
  const content =
    options.macroRules?.length && cFamilyExtensions.has(ext)
      ? stripMacros(rawContent, options.macroRules)
      : rawContent;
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
  const symbols = attachChildSymbols(extractSymbols(tree.rootNode, content)).map(capSignature);
  const { imports, references } = extractImportsAndReferences(tree.rootNode, symbols);

  return { symbols, imports, references };
}
