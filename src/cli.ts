#!/usr/bin/env node

import { tryDaemon } from "./daemon-client.js";

async function main(): Promise<void> {
  const result = await tryDaemon(process.argv, process.cwd(), process.env, process.stdout, process.stderr);
  if (result.handled) {
    process.exitCode = result.exitCode ?? 0;
    return;
  }
  const { runAce } = await import("./engine.js");
  process.exitCode = await runAce({
    argv: process.argv,
    cwd: process.cwd(),
    env: process.env,
    stdout: process.stdout,
    stderr: process.stderr,
    fallbackReason: result.fallbackReason,
  });
}

main().catch((error: unknown) => {
  process.stderr.write(`[ace] error: ${(error as Error).message}\n`);
  process.exitCode = 1;
});
