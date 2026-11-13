import { cp, readFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));

export const repoRoot = resolve(__dirname, "..");
export const fixturesRoot = resolve(__dirname, "fixtures");
export const webFixtureRoot = resolve(fixturesRoot, "web-project");
export const cppFixtureRoot = resolve(fixturesRoot, "cpp-project");
export const javaFixtureRoot = resolve(fixturesRoot, "java-project");
export const kotlinFixtureRoot = resolve(fixturesRoot, "kotlin-project");

export async function readFixture(relativePath) {
  return readFile(resolve(webFixtureRoot, relativePath), "utf-8");
}

export async function readCppFixture(relativePath) {
  return readFile(resolve(cppFixtureRoot, relativePath), "utf-8");
}

export async function readJavaFixture(relativePath) {
  return readFile(resolve(javaFixtureRoot, relativePath), "utf-8");
}

export async function readKotlinFixture(relativePath) {
  return readFile(resolve(kotlinFixtureRoot, relativePath), "utf-8");
}

export async function copyWebFixture(destination) {
  await cp(webFixtureRoot, destination, { recursive: true });
  return destination;
}

export async function copyCppFixture(destination) {
  await cp(cppFixtureRoot, destination, { recursive: true });
  return destination;
}

export async function copyJavaFixture(destination) {
  await cp(javaFixtureRoot, destination, { recursive: true });
  return destination;
}

export async function copyKotlinFixture(destination) {
  await cp(kotlinFixtureRoot, destination, { recursive: true });
  return destination;
}

export function tempFixturePrefix() {
  return join(tmpdir(), "ace-web-fixture-");
}
