import { createHash } from "crypto";

export function estimateTokens(text: string): number {
  if (!text) return 0;
  return Math.ceil(text.length / 3.5);
}

export function hashContent(content: string): string {
  return createHash("md5").update(content).digest("hex").slice(0, 12);
}

export function extractLines(
  content: string,
  start: number,
  end: number
): string {
  const lines = content.split("\n");
  return lines.slice(start - 1, end).join("\n");
}

export function getExtension(filePath: string): string {
  const dot = filePath.lastIndexOf(".");
  if (dot === -1) return "";
  return filePath.slice(dot + 1).toLowerCase();
}

/**
 * Orders two strings by Unicode code point, independent of locale or ICU data.
 * Plain `<` on JavaScript strings compares UTF-16 code units, which puts
 * astral characters (surrogate pairs) before U+E000..U+FFFF; this does not.
 * Used wherever output order must be reproducible by another implementation.
 */
export function compareCodePoints(a: string, b: string): number {
  if (a === b) return 0;
  const length = Math.min(a.length, b.length);
  for (let i = 0; i < length; i++) {
    const unitA = a.charCodeAt(i);
    const unitB = b.charCodeAt(i);
    if (unitA === unitB) continue;
    const surrogateA = unitA >= 0xd800 && unitA <= 0xdfff;
    const surrogateB = unitB >= 0xd800 && unitB <= 0xdfff;
    if (surrogateA !== surrogateB) return surrogateA ? 1 : -1;
    return unitA < unitB ? -1 : 1;
  }
  return a.length < b.length ? -1 : 1;
}

// Null-byte sniff on a leading sample: cheap, catches real binary formats
// (images, archives, compiled output), and unlike a strict UTF-8 decode
// check it doesn't flag legitimately-non-UTF8 text as binary.
export function isBinaryContent(buffer: Buffer, sniffBytes = 8192): boolean {
  const sample = buffer.subarray(0, Math.min(buffer.length, sniffBytes));
  return sample.includes(0);
}
