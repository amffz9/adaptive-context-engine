import type {
  CommandEnvelope,
  InspectData,
  LocateData,
  LsData,
  QueryData,
  RefsData,
  ReindexData,
  SearchData,
  StatsData,
} from "./contracts.js";

function renderSuggestions(envelope: CommandEnvelope<unknown>): string[] {
  if (envelope.suggestions.length === 0) {
    return [];
  }

  return [
    "",
    "Next:",
    ...envelope.suggestions.map((suggestion) => `  ${suggestion.command}`),
  ];
}

function renderInspect(data: InspectData): string {
  return data.content;
}

function renderSearch(data: SearchData): string {
  const lines: string[] = [];

  for (const result of data.results) {
    lines.push(
      `${result.file}:${result.lineStart}  ${result.exported ? "export " : ""}${result.kind} ${result.name}`
    );
    lines.push(`  ${result.signature}`);
    lines.push(`  Lines ${result.lineStart}-${result.lineEnd}, ~${result.tokens} tokens`);
    lines.push("");
  }

  return lines.join("\n").trimEnd();
}

function renderLocate(data: LocateData): string {
  const lines: string[] = [];

  for (const result of data.results) {
    lines.push(result.file);
    lines.push(`  score=${result.score} matched_on=${result.matchedOn.join(",")}`);
    lines.push(`  ${result.suggestedCommand}`);
    lines.push("");
  }

  return lines.join("\n").trimEnd();
}

function renderRefs(data: RefsData): string {
  const lines: string[] = [];

  if (data.definitions.length > 0) {
    lines.push("Definitions:");
    for (const definition of data.definitions) {
      lines.push(
        `  ${definition.file}:${definition.lineStart}  ${definition.kind} ${definition.name}`
      );
      lines.push(`  ${definition.signature}`);
      lines.push("");
    }
  }

  const groups: Array<["Exports", typeof data.exports] | ["Imports", typeof data.imports] | ["Usages", typeof data.usages]> = [
    ["Exports", data.exports],
    ["Imports", data.imports],
    ["Usages", data.usages],
  ];

  for (const [label, entries] of groups) {
    if (entries.length === 0) continue;
    lines.push(`${label}:`);
    for (const entry of entries) {
      const suffix =
        entry.kind === "usage" && entry.contextSymbol
          ? ` used in ${entry.contextSymbol}`
          : entry.source
            ? ` from "${entry.source}"`
            : "";
      lines.push(`  ${entry.file}:${entry.line}  ${entry.kind} ${entry.name}${suffix}`);
    }
    lines.push("");
  }

  return lines.join("\n").trimEnd();
}

function renderLs(data: LsData): string {
  const lines: string[] = [];
  for (const file of data.files) {
    lines.push(
      `${file.relativePath}  (${file.symbolCount} symbols, ~${file.totalTokens.toLocaleString()} tokens)`
    );
    if (file.symbols.length > 0) {
      lines.push(`  ${file.symbols.join(", ")}`);
    }
    lines.push("");
  }
  return lines.join("\n").trimEnd();
}

function renderStats(data: StatsData): string {
  return [
    `Project: ${data.project}`,
    `Files indexed: ${data.indexedFiles}`,
    `Total symbols: ${data.totalSymbols}`,
    ``,
    `Token estimates:`,
    `  Full reads (L3): ~${data.fullReadTokens.toLocaleString()} tokens`,
    `  Signatures (L1): ~${data.signatureTokens.toLocaleString()} tokens`,
    `  Savings at L1:   ~${data.savingsPct}%`,
    ``,
    `Languages:`,
    ...data.languages.map((language) => `  .${language.extension}: ${language.files} files`),
  ].join("\n");
}

function renderReindex(data: ReindexData): string {
  return `Reindexed ${data.indexed} files in ${data.elapsedMs}ms. Cache saved.`;
}

function renderQuery(data: QueryData): string {
  const lines: string[] = [];

  for (const result of data.results) {
    const head = result.symbol
      ? `${result.file}:${result.line}  ${result.kind} ${result.symbol}`
      : result.file;
    lines.push(head);
    if (result.signature) {
      lines.push(`  ${result.signature}`);
    }
    lines.push(`  score=${result.score} matched_on=${result.matchedOn.join(",")}`);
    lines.push(`  ${result.suggestedCommand}`);
    lines.push("");
  }

  return lines.join("\n").trimEnd();
}

export function renderText(envelope: CommandEnvelope<unknown>): string {
  if (!envelope.ok) {
    return envelope.error?.message ?? "Unknown error.";
  }

  let body = "";
  switch (envelope.command) {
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
      body = renderLs(envelope.data as LsData);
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
  }

  return [body, ...renderSuggestions(envelope)].join("\n").trimEnd();
}

export function renderJson(envelope: CommandEnvelope<unknown>): string {
  return JSON.stringify(envelope, null, 2);
}
