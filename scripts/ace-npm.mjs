#!/usr/bin/env node
// Cross-platform (Windows/macOS/Linux) replacement for the npm lifecycle
// steps this repo needs. Invoked via `node scripts/ace-npm.mjs <command>`
// so it works the same under cmd.exe, PowerShell, and POSIX shells.

import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const rootDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");

// node-gyp's Windows toolchain (MSVC) picks its C++ standard from binding.gyp
// per-target, not from CXXFLAGS. Keep this GCC/Clang-style override POSIX-only.
const env = {
  ...process.env,
  ...(process.platform === "win32"
    ? {}
    : { CXXFLAGS: process.env.CXXFLAGS || "-std=c++20" }),
};

function quoteArg(arg) {
  return /^[\w.:@/-]+$/.test(arg) ? arg : `"${arg.replace(/"/g, '\\"')}"`;
}

function step(args) {
  // shell: true so npm's platform shim (npm.cmd, npm.ps1, ...) resolves
  // correctly on Windows (direct CreateProcess of the shim fails with
  // EINVAL in some setups). A pre-quoted command string, rather than an
  // args array, avoids Node's shell-array-escaping deprecation warning.
  const command = ["npm", ...args].map(quoteArg).join(" ");
  const result = spawnSync(command, { cwd: rootDir, stdio: "inherit", env, shell: true });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}

function usage() {
  console.log(`Usage: node scripts/ace-npm.mjs <command> [args...]

Commands:
  install    npm install with the flags this repo needs
  ci         npm ci with the flags this repo needs
  build      npm run build
  test       build, then run the repo test suite
  dev        npm run dev
  start      npm run start
  link       npm link after a successful build
  all        install, build, then link`);
}

const [cmd = "all", ...rest] = process.argv.slice(2);

switch (cmd) {
  case "install":
    step(["install", "--legacy-peer-deps", ...rest]);
    break;
  case "ci":
    step(["ci", "--legacy-peer-deps", ...rest]);
    break;
  case "build":
    step(["run", "--silent", "build:raw", "--", ...rest]);
    break;
  case "test":
    step(["run", "--silent", "build:raw"]);
    step(["run", "--silent", "test:raw", "--", ...rest]);
    break;
  case "dev":
    step(["run", "--silent", "dev:raw", "--", ...rest]);
    break;
  case "start":
    step(["run", "--silent", "start:raw", "--", ...rest]);
    break;
  case "link":
    step(["run", "--silent", "build:raw"]);
    step(["link", ...rest]);
    break;
  case "all":
    step(["install", "--legacy-peer-deps", ...rest]);
    step(["run", "--silent", "build:raw"]);
    step(["link"]);
    break;
  default:
    usage();
    process.exit(1);
}
