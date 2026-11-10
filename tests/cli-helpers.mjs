import { execFile as execFileCb } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const execFile = promisify(execFileCb);
const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const cliPath = resolve(repoRoot, "dist/cli.js");

// ACE_BIN points the black-box tests at a native `ace` executable (the Rust build) instead of
// `node dist/cli.js`. Unset, the Node build runs exactly as before.
const nativeBinary = process.env.ACE_BIN ? resolve(process.env.ACE_BIN) : undefined;
export const usingNativeBinary = nativeBinary !== undefined;

export async function runAce(cwd, args, env = {}) {
  const [command, commandArgs] = nativeBinary
    ? [nativeBinary, args]
    : [process.execPath, [cliPath, ...args]];
  try {
    const result = await execFile(command, commandArgs, {
      cwd,
      env: { ...process.env, ...env },
    });
    return { code: 0, stdout: result.stdout, stderr: result.stderr };
  } catch (error) {
    return {
      code: error.code ?? 1,
      stdout: error.stdout ?? "",
      stderr: error.stderr ?? "",
    };
  }
}
