import { readFile } from "fs/promises";
import { resolve } from "path";
import type { FileIndex, RetrievalLevel, SymbolInfo, SymbolKind } from "./types.js";
import type { InspectData } from "./contracts.js";
import { extractLines, estimateTokens } from "./util.js";
import { IndexStore } from "./index-store.js";

function topLevelSymbolNames(file: FileIndex): Set<string> {
  return new Set(
    file.symbols.filter((symbol) => !symbol.parent).map((symbol) => symbol.name)
  );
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
    if (
      symbolFilter?.length &&
      !symbolFilter.some((name) => symbol.name.toLowerCase() === name.toLowerCase())
    ) {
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
  localParents: Set<string>
): string {
  if (!symbol.parent) {
    return symbol.name;
  }

  if (hasLocalParent(symbol, localParents)) {
    return `${symbol.parent}.${symbol.name}`;
  }

  if (symbol.kind === "method") {
    return `${symbol.parent}.prototype.${symbol.name}`;
  }

  return `${symbol.parent}.${symbol.name}`;
}

// ── Budget tracker ─────────────────────────────────────────────────

export class BudgetTracker {
  private tokensServed = 0;
  private readCount = 0;

  constructor(private budget: number = 200_000) {}

  record(tokens: number): void {
    this.tokensServed += tokens;
    this.readCount++;
  }

  get used(): number {
    return this.tokensServed;
  }

  get reads(): number {
    return this.readCount;
  }

  recommendedMaxLevel(): RetrievalLevel {
    const pct = this.tokensServed / this.budget;
    if (pct < 0.3) return "L3";
    if (pct < 0.5) return "L2";
    if (pct < 0.75) return "L1";
    return "L0";
  }

  statusLine(): string {
    const pct = Math.round((this.tokensServed / this.budget) * 100);
    const rec = this.recommendedMaxLevel();
    return `Context budget: ~${this.tokensServed.toLocaleString()}/${this.budget.toLocaleString()} tokens (${pct}%) | ${this.readCount} reads | recommended max: ${rec}`;
  }
}

// ── Retrieval engine ───────────────────────────────────────────────

export class Retrieval {
  constructor(
    private index: IndexStore,
    private budget: BudgetTracker
  ) {}

  formatL0(file: FileIndex, kindFilter?: SymbolKind[]): string {
    const localParents = topLevelSymbolNames(file);
    const lines = [
      `${file.relativePath}  (~${file.totalTokens.toLocaleString()} tokens, ${file.symbols.length} symbols)`,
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
            `  ${sym.kind} ${formatL0SymbolName(sym, localParents)}${exp}${children}`
          );
        }
      } else {
        for (const sym of file.symbols) {
          if (!sym.parent) {
            const exp = sym.exported ? " [exported]" : "";
            const children =
              sym.children.length > 0
                ? ` -> { ${sym.children.join(", ")} }`
                : "";
            lines.push(`  ${sym.kind} ${sym.name}${exp}${children}`);
          }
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
              `  ${sym.kind} ${formatL0SymbolName(sym, localParents)}${exp}`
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

    const result = lines.join("\n");
    this.budget.record(estimateTokens(result));
    return result;
  }

  formatL1(
    file: FileIndex,
    symbolFilter?: string[],
    kindFilter?: SymbolKind[]
  ): string {
    const localParents = topLevelSymbolNames(file);
    const lines = [
      `${file.relativePath}  (signatures, ~${file.totalTokens.toLocaleString()} tokens full)`,
      "",
    ];

    const symbols = filteredSymbols(file, localParents, symbolFilter, kindFilter);

    for (const sym of symbols) {
      lines.push(
        `${sym.exported ? "export " : ""}${sym.signature}${unresolvedOwnerNote(sym, localParents)}`
      );
      if (!symbolFilter?.length && !kindFilter?.length && sym.children.length > 0) {
        const childSyms = file.symbols.filter((s) => s.parent === sym.name);
        for (const child of childSyms) {
          lines.push(`  ${child.signature}`);
        }
      }
      lines.push("");
    }

    const result = lines.join("\n").trimEnd();
    this.budget.record(estimateTokens(result));
    return result;
  }

  async formatL2(
    file: FileIndex,
    symbolNames: string[],
    kindFilter?: SymbolKind[]
  ): Promise<string> {
    const content = await readFile(file.filePath, "utf-8");
    const localParents = topLevelSymbolNames(file);
    const lines: string[] = [
      `${file.relativePath}  (targeted read: ${symbolNames.join(", ")})`,
      "",
    ];

    const lowerNames = symbolNames.map((n) => n.toLowerCase());

    for (const sym of file.symbols) {
      if (
        lowerNames.includes(sym.name.toLowerCase()) &&
        matchesKinds(sym, kindFilter)
      ) {
        const source = extractLines(content, sym.lineStart, sym.lineEnd);
        lines.push(`// -- ${sym.kind} ${sym.name} (L${sym.lineStart}-${sym.lineEnd}) --`);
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
            `  ${sym.kind} ${formatL0SymbolName(sym, localParents)} (L${sym.lineStart}-${sym.lineEnd})${unresolvedOwnerNote(sym, localParents)}`
          );
        }
      }
    }

    const result = lines.join("\n").trimEnd();
    this.budget.record(estimateTokens(result));
    return result;
  }

  async formatL3(file: FileIndex): Promise<string> {
    const content = await readFile(file.filePath, "utf-8");
    const header = `${file.relativePath}  (full read, ~${file.totalTokens.toLocaleString()} tokens)`;
    const result = `${header}\n\n${content}`;
    this.budget.record(estimateTokens(result));
    return result;
  }

  async inspect(
    filePath: string,
    level?: RetrievalLevel,
    symbolFilter?: string[],
    kindFilter?: SymbolKind[]
  ): Promise<string> {
    const result = await this.inspectData(filePath, level, symbolFilter, kindFilter);
    return result.data.content;
  }

  async inspectData(
    filePath: string,
    level?: RetrievalLevel,
    symbolFilter?: string[],
    kindFilter?: SymbolKind[]
  ): Promise<{ data: InspectData; estimatedTokens: number }> {
    const absPath = resolve(filePath);
    await this.index.indexFile(absPath);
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
          this.budget.record(estimateTokens(result));
        } else {
          result = await this.formatL2(file, symbolFilter, kindFilter);
        }
        break;
      case "L3":
        result = await this.formatL3(file);
        break;
      default:
        result = this.formatL1(file, symbolFilter, kindFilter);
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
