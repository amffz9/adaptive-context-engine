/** Lightweight command-line parsing shared by the client fast path and engine. */
export interface AceArgs {
  command: string;
  positional: string[];
  flags: Record<string, string | string[]>;
}

export class AceArgumentError extends Error {
  readonly exitCode = 2;
}

export const ROUTED_COMMANDS = new Set([
  "query", "q", "search", "s", "refs", "r", "locate", "f",
  "inspect", "i", "ls", "l", "stats", "embed", "reindex",
]);

const BOOLEAN_FLAGS = new Set([
  "json", "quiet", "exact", "tree", "explain", "symbols-only",
  "files-only", "no-embed", "embed-only", "force", "all", "no-daemon",
  "foreground", "profile",
]);

const VALUE_FLAGS = new Set([
  "max", "level", "root", "from", "kinds", "kind", "symbols", "symbol",
  "model", "older-than", "device", "dtype", "batch-size", "write-batch-size",
  "sample-size",
]);

export function parseArgs(argv: string[]): AceArgs {
  const values = argv.slice(2);
  let command: string | undefined;
  const positional: string[] = [];
  const flags: Record<string, string | string[]> = {};
  const addFlag = (key: string, value: string) => {
    const current = flags[key];
    if (current === undefined) flags[key] = value;
    else if (Array.isArray(current)) current.push(value);
    else flags[key] = [current, value];
  };

  for (let i = 0; i < values.length; i++) {
    const arg = values[i];
    if (!arg.startsWith("--")) {
      if (command === undefined) command = arg;
      else positional.push(arg);
      continue;
    }
    const body = arg.slice(2);
    const eqIndex = body.indexOf("=");
    const key = eqIndex >= 0 ? body.slice(0, eqIndex) : body;
    const inlineValue = eqIndex >= 0 ? body.slice(eqIndex + 1) : undefined;
    if (key === "help" && command === undefined) {
      command = "help";
      continue;
    }
    if (BOOLEAN_FLAGS.has(key)) {
      addFlag(key, inlineValue ?? "true");
      continue;
    }
    if (VALUE_FLAGS.has(key)) {
      if (inlineValue !== undefined) addFlag(key, inlineValue);
      else {
        const next = values[i + 1];
        if (next === undefined || next.startsWith("--")) {
          throw new AceArgumentError(`Missing value for --${key}`);
        }
        addFlag(key, next);
        i++;
      }
      continue;
    }
    throw new AceArgumentError(`Unknown flag: --${key}`);
  }
  return { command: command ?? "help", positional, flags };
}

export function getFlagValues(args: AceArgs, key: string): string[] {
  const value = args.flags[key];
  return value === undefined ? [] : Array.isArray(value) ? value : [value];
}

export function getLastFlagValue(args: AceArgs, key: string): string | undefined {
  return getFlagValues(args, key).at(-1);
}

export function hasFlag(args: AceArgs, key: string): boolean {
  const value = getLastFlagValue(args, key);
  return value !== undefined && value !== "false";
}

export function isRoutedCommand(args: AceArgs): boolean {
  return ROUTED_COMMANDS.has(args.command);
}
