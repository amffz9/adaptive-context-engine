import { relative } from "path";
import type {
  CacheData,
  CommandEnvelope,
  EmbedData,
  InspectData,
  LocateData,
  LsData,
  QueryData,
  RefsData,
  RefsReference,
  ReindexData,
  SearchData,
  StatsData,
} from "./contracts.js";

function renderInspect(data: InspectData): string {
  return data.content;
}

function renderSearch(data: SearchData): string {
  const lines: string[] = [];
  if (!data.nameMatched) {
    lines.push(`No symbol named "${data.query}". Partial matches:`);
  }

  for (const result of data.results) {
    lines.push(
      `${result.file}:${result.lineStart}  ${result.exported ? "export " : ""}${result.kind} ${result.name}`
    );
    lines.push(`  ${result.signature}`);
  }

  return lines.join("\n").trimEnd();
}

function renderLocate(data: LocateData): string {
  const lines: string[] = [];

  for (const result of data.results) {
    lines.push(result.file);
  }

  return lines.join("\n").trimEnd();
}

function renderRefs(data: RefsData): string {
  const lines: string[] = [
    "Name-based reference candidates (binding identity is not resolved).",
    "",
  ];

  if (data.definitions.length > 0) {
    lines.push("Definitions:");
    for (const definition of data.definitions) {
      lines.push(
        `  ${definition.file}:${definition.lineStart}  ${definition.kind} ${definition.name}`
      );
      lines.push(`  ${definition.signature}`);
    }
  }

  const groups: Array<[string, RefsReference[]]> = [
    ["Exports", data.exports],
    ["Imports", data.imports],
    ["Usages", data.usages],
    ["Member references", data.members ?? []],
  ];

  for (const [label, entries] of groups) {
    if (entries.length === 0) continue;
    lines.push(`${label}:`);
    for (const entry of entries) {
      const suffix =
        (entry.kind === "usage" || entry.kind === "member") && entry.contextSymbol
          ? ` used in ${entry.contextSymbol}`
          : entry.source
            ? ` from "${entry.source}"`
            : "";
      lines.push(`  ${entry.file}:${entry.line}  ${entry.kind} ${entry.name}${suffix}`);
    }
  }

  return lines.join("\n").trimEnd();
}

function renderLs(data: LsData, root: string): string {
  // Compute the prefix to strip so tree output is rooted at data.dir, not the project root.
  const relDir = relative(root, data.dir).replace(/\\/g, "/");
  const prefix = relDir ? relDir + "/" : "";

  if (!data.tree) {
    const lines: string[] = [];
    for (const file of data.files) {
      lines.push(
        `${file.relativePath}  (${file.symbolCount} symbols, ~${file.totalTokens} tokens)`
      );
      if (file.symbols.length > 0) {
        lines.push(`  ${file.symbols.join(", ")}`);
      }
    }
    return lines.join("\n").trimEnd();
  }

  // Tree mode: group by directory with headers, rooted at the requested dir.
  const lines: string[] = [];
  const seenDirs = new Set<string>();

  for (const file of data.files) {
    const localPath = prefix && file.relativePath.startsWith(prefix)
      ? file.relativePath.slice(prefix.length)
      : file.relativePath;
    const parts = localPath.split("/");
    const fileName = parts.at(-1)!;
    const dirPath = parts.slice(0, -1).join("/");

    // Emit directory headers for any unseen ancestor directories
    if (dirPath) {
      const segments = dirPath.split("/");
      for (let i = 1; i <= segments.length; i++) {
        const ancestor = segments.slice(0, i).join("/");
        if (!seenDirs.has(ancestor)) {
          seenDirs.add(ancestor);
          lines.push(`${"  ".repeat(i - 1)}${segments[i - 1]}/`);
        }
      }
    }

    const indent = dirPath ? "  ".repeat(parts.length - 1) : "";
    lines.push(`${indent}${fileName}  (${file.symbolCount} symbols, ~${file.totalTokens} tokens)`);
  }

  return lines.join("\n").trimEnd();
}

function renderStats(data: StatsData): string {
  const vectors = data.vectors;
  const vectorLine =
    vectors && vectors.model !== null && vectors.embedded > 0
      ? `Vectors: ${vectors.embedded}/${vectors.total} symbols (${vectors.model}, dim ${vectors.dim})`
      : 'Vectors: none (run "ace embed")';
  return [
    `Project: ${data.project}`,
    `Files indexed: ${data.indexedFiles}`,
    `Total symbols: ${data.totalSymbols}`,
    vectorLine,
    `Token estimates:`,
    `  Full reads (L3): ~${data.fullReadTokens} tokens`,
    `  Signatures (L1): ~${data.signatureTokens} tokens`,
    `  Savings at L1:   ~${data.savingsPct}%`,
    `Languages:`,
    ...data.languages.map((language) => `  .${language.extension}: ${language.files} files`),
  ].join("\n");
}

function renderReindex(data: ReindexData): string {
  return `Reindexed ${data.indexed} files in ${data.elapsedMs}ms. Cache saved.`;
}

function renderEmbed(data: EmbedData): string {
  const seconds = (data.elapsedMs / 1000).toFixed(1);
  return `Embedded ${data.embedded} symbols (${data.reused} reused from cache) with ${data.model} [dim ${data.dim}] in ${seconds}s`;
}

function renderQuery(data: QueryData): string {
  const lines: string[] = [];
  if (data.explain && data.mode) {
    lines.push(`query "${data.query}" (${data.mode})`);
  }
  const reasonLabels: Record<string, string> = {
    exact: "exact",
    prefix: "prefix",
    name: "name",
    path: "path",
    doc: "doc",
    signature: "sig",
    import: "import",
    reference: "ref",
    candidate: "candidate",
  };

  for (const result of data.results) {
    const head = result.symbol
      ? `${result.file}:${result.line}  ${result.kind} ${result.symbol}`
      : result.file;
    const reason = result.primaryReason ? reasonLabels[result.primaryReason] ?? result.primaryReason : "";
    const coverage =
      result.matchedSemanticTokens !== undefined && result.totalSemanticTokens
        ? ` ${result.matchedSemanticTokens}/${result.totalSemanticTokens}`
        : "";
    const suffix = reason ? `  [${reason}${coverage}]` : "";
    lines.push(`${head}${suffix}`);
    if (data.explain) {
      const explainParts: string[] = [];
      if (result.matchedTokens && result.matchedTokens.length > 0) {
        explainParts.push(`matched: ${result.matchedTokens.join(", ")}`);
      }
      if (result.reasons && result.reasons.length > 0) {
        explainParts.push(`reasons: ${result.reasons.join(", ")}`);
      }
      if (result.lexicalRank !== undefined) {
        explainParts.push(`lexical rank: ${result.lexicalRank}`);
      }
      if (result.denseRank !== undefined) {
        explainParts.push(`dense rank: ${result.denseRank}`);
      }
      if (result.denseSimilarity !== undefined) {
        explainParts.push(`dense sim: ${result.denseSimilarity.toFixed(2)}`);
      }
      if (explainParts.length > 0) {
        lines.push(`  ${explainParts.join("; ")}`);
      }
    }
  }

  return lines.join("\n").trimEnd();
}

export function renderText(envelope: CommandEnvelope<unknown>): string {
  if (!envelope.ok) {
    return envelope.error?.message ?? "Unknown error.";
  }

  let body = "";
  switch (envelope.command) {
    case "cache": {
      const data = envelope.data as CacheData;
      body = data.action === "list"
        ? data.indexes.map(entry => `${entry.root}\n  ${entry.indexPath}  ${entry.sizeBytes} bytes  last used ${entry.lastUsedAt}  root ${entry.rootExists ? "exists" : "missing"}`).join("\n")
        : `Removed ${data.removed.length} cached index(es).`;
      break;
    }
    case "inspect":
      body = renderInspect(envelope.data as InspectData);
      break;
    case "locate":
      body = renderLocate(envelope.data as LocateData);
      break;
    case "search":
      body = renderSearch(envelope.data as SearchData);
      break;
    case "refs":
      body = renderRefs(envelope.data as RefsData);
      break;
    case "ls":
      body = renderLs(envelope.data as LsData, envelope.root);
      break;
    case "stats":
      body = renderStats(envelope.data as StatsData);
      break;
    case "reindex":
      body = renderReindex(envelope.data as ReindexData);
      break;
    case "query":
      body = renderQuery(envelope.data as QueryData);
      break;
    case "embed":
      body = renderEmbed(envelope.data as EmbedData);
      break;
  }

  return body.trimEnd();
}

export function renderJson(envelope: CommandEnvelope<unknown>): string {
  return JSON.stringify(envelope, null, 2);
}
