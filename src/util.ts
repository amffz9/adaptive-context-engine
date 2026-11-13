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

// Null-byte sniff on a leading sample: cheap, catches real binary formats
// (images, archives, compiled output), and unlike a strict UTF-8 decode
// check it doesn't flag legitimately-non-UTF8 text as binary.
export function isBinaryContent(buffer: Buffer, sniffBytes = 8192): boolean {
  const sample = buffer.subarray(0, Math.min(buffer.length, sniffBytes));
  return sample.includes(0);
}
