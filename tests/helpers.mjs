import { cp, readFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));

export const repoRoot = resolve(__dirname, "..");
export const fixturesRoot = resolve(__dirname, "fixtures");
export const webFixtureRoot = resolve(fixturesRoot, "web-project");

export async function readFixture(relativePath) {
  return readFile(resolve(webFixtureRoot, relativePath), "utf-8");
}

export async function copyWebFixture(destination) {
  await cp(webFixtureRoot, destination, { recursive: true });
  return destination;
}

export function tempFixturePrefix() {
  return join(tmpdir(), "ace-web-fixture-");
}
