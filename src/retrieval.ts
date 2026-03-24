import { readFile } from "fs/promises";
import { resolve } from "path";
import type { FileIndex, RetrievalLevel } from "./types.js";
import { extractLines, estimateTokens } from "./util.js";
import { IndexStore } from "./index-store.js";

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

  formatL0(file: FileIndex): string {
    const lines = [
      `${file.relativePath}  (~${file.totalTokens.toLocaleString()} tokens, ${file.symbols.length} symbols)`,
      "",
    ];

    if (file.symbols.length > 0) {
      lines.push("Symbols:");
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

  formatL1(file: FileIndex, symbolFilter?: string[]): string {
    const lines = [
      `${file.relativePath}  (signatures, ~${file.totalTokens.toLocaleString()} tokens full)`,
      "",
    ];

    const symbols = symbolFilter
      ? file.symbols.filter((s) =>
          symbolFilter.some(
            (f) => s.name.toLowerCase() === f.toLowerCase()
          )
        )
      : file.symbols.filter((s) => !s.parent);

    for (const sym of symbols) {
      lines.push(`${sym.exported ? "export " : ""}${sym.signature}`);
      if (sym.children.length > 0) {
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
    symbolNames: string[]
  ): Promise<string> {
    const content = await readFile(file.filePath, "utf-8");
    const lines: string[] = [
      `${file.relativePath}  (targeted read: ${symbolNames.join(", ")})`,
      "",
    ];

    const lowerNames = symbolNames.map((n) => n.toLowerCase());

    for (const sym of file.symbols) {
      if (lowerNames.includes(sym.name.toLowerCase())) {
        const source = extractLines(content, sym.lineStart, sym.lineEnd);
        lines.push(`// -- ${sym.kind} ${sym.name} (L${sym.lineStart}-${sym.lineEnd}) --`);
        lines.push(source);
        lines.push("");
      }
    }

    if (lines.length <= 2) {
      lines.push(
        `No symbols matched [${symbolNames.join(", ")}]. Available symbols:`
      );
      for (const sym of file.symbols) {
        if (!sym.parent) {
          lines.push(`  ${sym.kind} ${sym.name} (L${sym.lineStart}-${sym.lineEnd})`);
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
    symbolFilter?: string[]
  ): Promise<string> {
    const absPath = resolve(filePath);
    await this.index.indexFile(absPath);
    const file = this.index.getFile(absPath);

    if (!file) {
      return `File not found or unsupported language: ${filePath}`;
    }

    const effectiveLevel =
      level ?? (symbolFilter?.length ? "L2" : "L1");

    const recommended = this.budget.recommendedMaxLevel();
    const levelNum = parseInt(effectiveLevel[1]);
    const recNum = parseInt(recommended[1]);
    let warning = "";
    if (levelNum > recNum) {
      warning = `\n[Budget advisory] Recommended max: ${recommended}, serving ${effectiveLevel}. ${this.budget.statusLine()}\n\n`;
    }

    let result: string;
    switch (effectiveLevel) {
      case "L0":
        result = this.formatL0(file);
        break;
      case "L1":
        result = this.formatL1(file, symbolFilter);
        break;
      case "L2":
        if (!symbolFilter?.length) {
          result =
            this.formatL1(file) +
            "\n\nTip: pass symbol names to read their full source at L2.";
        } else {
          result = await this.formatL2(file, symbolFilter);
        }
        break;
      case "L3":
        result = await this.formatL3(file);
        break;
      default:
        result = this.formatL1(file, symbolFilter);
    }

    return warning + result;
  }
}
