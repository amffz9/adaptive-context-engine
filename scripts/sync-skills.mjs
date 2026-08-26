#!/usr/bin/env node
// Sync ace-code-navigation skill from project source to global locations.
// Intended as a pre-commit hook or manual sync step. Cross-platform
// (Windows/macOS/Linux) replacement for sync-skills.sh.

import { cpSync, existsSync, mkdirSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const src = join(repoRoot, "skills", "ace-code-navigation");

if (!existsSync(src)) {
  console.error(`[sync-skills] Source not found: ${src}`);
  process.exit(0);
}

const targets = [
  join(homedir(), ".claude", "skills", "ace-code-navigation"),
  join(homedir(), ".codex", "skills", "ace-code-navigation"),
];

for (const target of targets) {
  mkdirSync(target, { recursive: true });
  cpSync(join(src, "SKILL.md"), join(target, "SKILL.md"), { force: true });

  const agentsDir = join(src, "agents");
  if (existsSync(agentsDir)) {
    mkdirSync(join(target, "agents"), { recursive: true });
    cpSync(agentsDir, join(target, "agents"), { recursive: true, force: true });
  }

  console.log(`[sync-skills] Updated ${target}`);
}
