import { readFile } from "fs/promises";
import { resolve } from "path";
import type { FileIndex, RetrievalLevel, SymbolInfo, SymbolKind } from "./types.js";
import type { InspectData } from "./contracts.js";
import { extractLines, estimateTokens, getExtension } from "./util.js";
import { lastQualifiedSegment } from "./relevance.js";
import { IndexStore } from "./index-store.js";

// Every symbol defined in the file can own members, not just parent-less
// ones — a class nested in a C++ namespace is a local owner too.
function topLevelSymbolNames(file: FileIndex): Set<string> {
  return new Set(file.symbols.map((symbol) => symbol.name));
}

const cFamilyExtensions = new Set(["c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx"]);

function qualifiedSeparator(file: FileIndex): string {
  return cFamilyExtensions.has(getExtension(file.relativePath)) ? "::" : ".";
}

// `--symbol foo` matches a symbol named `foo` or `Widget::foo`.
function matchesSymbolName(symbol: SymbolInfo, requested: string[]): boolean {
  const name = symbol.name.toLowerCase();
  const segment = lastQualifiedSegment(symbol.name).toLowerCase();
  return requested.some((wanted) => {
    const lower = wanted.toLowerCase();
    return lower === name || lower === segment;
  });
}

function hasLocalParent(symbol: SymbolInfo, localParents: Set<string>): boolean {
  return Boolean(symbol.parent && localParents.has(symbol.parent));
}

function unresolvedOwnerNote(
  symbol: SymbolInfo,
  localParents: Set<string>
): string {
  if (!symbol.parent || hasLocalParent(symbol, localParents)) {
    return "";
  }

  return ` [owner not defined in this file: ${symbol.parent}]`;
}

function matchesKinds(
  symbol: SymbolInfo,
  kindFilter?: SymbolKind[]
): boolean {
  return !kindFilter?.length || kindFilter.includes(symbol.kind);
}

function filteredSymbols(
  file: FileIndex,
  localParents: Set<string>,
  symbolFilter?: string[],
  kindFilter?: SymbolKind[]
): SymbolInfo[] {
  return file.symbols.filter((symbol) => {
    if (symbolFilter?.length && !matchesSymbolName(symbol, symbolFilter)) {
      return false;
    }

    if (!matchesKinds(symbol, kindFilter)) {
      return false;
    }

    if (symbolFilter?.length || kindFilter?.length) {
      return true;
    }

    return !symbol.parent || !hasLocalParent(symbol, localParents);
  });
}

function formatL2Usage(file: FileIndex): string {
  return [
    `${file.relativePath}  (L2 requires symbol names)`,
    "",
    `Usage: ace inspect ${file.relativePath} --level L2 --symbols name1,name2`,
    `   or: ace inspect ${file.relativePath} --level L2 --symbol name1 --symbol name2`,
    `Tip: use ace inspect ${file.relativePath} --level L1 to browse signatures first.`,
    `Tip: quote shell-special names like '$foo' or '&--primary'.`,
  ].join("\n");
}

function formatL0SymbolName(
  symbol: SymbolInfo,
  localParents: Set<string>,
  file: FileIndex
): string {
  if (!symbol.parent) {
    return symbol.name;
  }

  const separator = qualifiedSeparator(file);

  if (hasLocalParent(symbol, localParents)) {
    return `${symbol.parent}${separator}${symbol.name}`;
  }

  // `.prototype.` is a JS/TS idiom; C-family files use `Owner::member`.
  if (symbol.kind === "method" && separator === ".") {
    return `${symbol.parent}.prototype.${symbol.name}`;
  }

  return `${symbol.parent}${separator}${symbol.name}`;
}

// ── Retrieval engine ───────────────────────────────────────────────

export class Retrieval {
  constructor(private index: IndexStore) {}

  formatL0(file: FileIndex, kindFilter?: SymbolKind[]): string {
    const localParents = topLevelSymbolNames(file);
    const lines = [
      `${file.relativePath}  (~${file.totalTokens} tokens, ${file.symbols.length} symbols)`,
      "",
    ];

    if (file.symbols.length > 0) {
      lines.push("Symbols:");
      if (kindFilter?.length) {
        for (const sym of filteredSymbols(file, localParents, undefined, kindFilter)) {
          const exp = sym.exported ? " [exported]" : "";
          const children =
            !sym.parent && sym.children.length > 0
              ? ` -> { ${sym.children.join(", ")} }`
              : "";
          lines.push(
            `  ${sym.kind} ${formatL0SymbolName(sym, localParents, file)}${exp}${children}`
          );
        }
      } else {
        // Top-level symbols, plus nested containers that own members of
        // their own (e.g. a class inside a C++ namespace).
        for (const sym of file.symbols) {
          const nestedContainer =
            sym.parent && hasLocalParent(sym, localParents) && sym.children.length > 0;
          if (sym.parent && !nestedContainer) continue;

          const exp = sym.exported ? " [exported]" : "";
          const children =
            sym.children.length > 0
              ? ` -> { ${sym.children.join(", ")} }`
              : "";
          lines.push(
            `  ${sym.kind} ${formatL0SymbolName(sym, localParents, file)}${exp}${children}`
          );
        }

        const unresolvedSymbols = file.symbols.filter(
          (symbol) => symbol.parent && !hasLocalParent(symbol, localParents)
        );
        if (unresolvedSymbols.length > 0) {
          lines.push("");
          lines.push("Symbols with owners not defined in this file:");
          for (const sym of unresolvedSymbols) {
            const exp = sym.exported ? " [exported]" : "";
            lines.push(
              `  ${sym.kind} ${formatL0SymbolName(sym, localParents, file)}${exp}`
            );
          }
        }
      }
    }

    if (file.imports.length > 0) {
      lines.push("");
      lines.push(
        `Imports: ${file.imports.map((i) => i.source).join(", ")}`
      );
    }

    return lines.join("\n");
  }

  formatL1(
    file: FileIndex,
    symbolFilter?: string[],
    kindFilter?: SymbolKind[]
  ): string {
    const localParents = topLevelSymbolNames(file);
    const lines = [
      `${file.relativePath}  (~${file.totalTokens} tokens full)`,
      "",
    ];

    const symbols = filteredSymbols(file, localParents, symbolFilter, kindFilter);

    for (const sym of symbols) {
      lines.push(
        `${sym.exported ? "export " : ""}${sym.signature}${unresolvedOwnerNote(sym, localParents)}`
      );
      if (!symbolFilter?.length && !kindFilter?.length && sym.children.length > 0) {
        // Render members recursively so nested containers (a class inside a
        // namespace, a struct inside a class) show their own members indented.
        const visited = new Set<string>([sym.name]);
        const renderChildren = (parentName: string, depth: number): void => {
          for (const child of file.symbols) {
            if (child.parent !== parentName) continue;
            lines.push(`${"  ".repeat(depth)}${child.signature}`);
            if (child.children.length > 0 && !visited.has(child.name)) {
              visited.add(child.name);
              renderChildren(child.name, depth + 1);
            }
          }
        };
        renderChildren(sym.name, 1);
      }
      lines.push("");
    }

    return lines.join("\n").trimEnd();
  }

  async formatL2(
    file: FileIndex,
    symbolNames: string[],
    kindFilter?: SymbolKind[],
    validatedSource?: string
  ): Promise<string> {
    const content = validatedSource ?? (await readFile(file.filePath, "utf-8"));
    const localParents = topLevelSymbolNames(file);
    const lines: string[] = [
      `${file.relativePath}  (targeted read: ${symbolNames.join(", ")})`,
      "",
    ];

    for (const sym of file.symbols) {
      if (matchesSymbolName(sym, symbolNames) && matchesKinds(sym, kindFilter)) {
        const source = extractLines(content, sym.lineStart, sym.lineEnd);
        lines.push(`// ${sym.kind} ${sym.name} L${sym.lineStart}-${sym.lineEnd}`);
        if (sym.docComment) {
          lines.push(sym.docComment);
        }
        lines.push(source);
        lines.push("");
      }
    }

    if (lines.length <= 2) {
      lines.push(
        `No symbols matched [${symbolNames.join(", ")}]. Available symbols:`
      );
      for (const sym of filteredSymbols(file, localParents, undefined, kindFilter)) {
        if (!sym.parent || !hasLocalParent(sym, localParents) || kindFilter?.length) {
          lines.push(
            `  ${sym.kind} ${formatL0SymbolName(sym, localParents, file)} (L${sym.lineStart}-${sym.lineEnd})${unresolvedOwnerNote(sym, localParents)}`
          );
        }
      }
    }

    return lines.join("\n").trimEnd();
  }

  async formatL3(file: FileIndex, validatedSource?: string): Promise<string> {
    const content = validatedSource ?? (await readFile(file.filePath, "utf-8"));
    const header = `${file.relativePath}  (~${file.totalTokens} tokens)`;
    return `${header}\n\n${content}`;
  }

  async inspectData(
    filePath: string,
    level?: RetrievalLevel,
    symbolFilter?: string[],
    kindFilter?: SymbolKind[]
  ): Promise<{ data: InspectData; estimatedTokens: number }> {
    const absPath = resolve(filePath);
    const { source: validatedSource } = await this.index.validateFile(absPath);
    const file = this.index.getFile(absPath);

    if (!file) {
      throw new Error(`File not found or unsupported language: ${filePath}`);
    }

    const effectiveLevel =
      level ?? (symbolFilter?.length ? "L2" : "L1");

    let result: string;
    switch (effectiveLevel) {
      case "L0":
        result = this.formatL0(file, kindFilter);
        break;
      case "L1":
        result = this.formatL1(file, symbolFilter, kindFilter);
        break;
      case "L2":
        if (!symbolFilter?.length) {
          result = formatL2Usage(file);
        } else {
          result = await this.formatL2(file, symbolFilter, kindFilter, validatedSource);
        }
        break;
      case "L3":
        result = await this.formatL3(file, validatedSource);
        break;
      default:
        throw new Error(`Invalid retrieval level: ${effectiveLevel}`);
    }

    return {
      data: {
        file: file.relativePath,
        level: effectiveLevel,
        symbols: symbolFilter,
        kinds: kindFilter,
        content: result,
      },
      estimatedTokens: estimateTokens(result),
    };
  }
}
