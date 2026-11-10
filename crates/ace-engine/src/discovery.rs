//! File discovery and change detection. Packet P5.
//! Contract: `plans/rust-port/contracts/discovery-location.md`.

use std::path::{Path, PathBuf};

/// Result of `stat` on one candidate.
#[derive(Debug, Clone, PartialEq)]
pub enum FileStat {
    /// A regular file.
    File { mtime_ms: f64, size: u64 },
    /// `ENOENT` or `ENOTDIR`: the row is removed.
    Absent,
    /// Not a regular file (a directory named `x.ts`): skipped.
    NotFile,
    /// Another error: the row is kept and a failure recorded.
    Failed(String),
}

/// Every candidate file under `root`, sorted by code point of the whole path.
pub fn discover(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let _ = root;
    unimplemented!("packet P5")
}

/// Parallel `stat` of every path, in order.
pub fn stat_sweep(paths: &[PathBuf]) -> Vec<FileStat> {
    let _ = paths;
    unimplemented!("packet P5")
}

/// A NUL byte in the first 8000 bytes.
pub fn looks_binary_bytes(bytes: &[u8]) -> bool {
    let _ = bytes;
    unimplemented!("packet P5")
}

/// A NUL in the first 8000 UTF-16 characters of decoded text (the `inspect` path).
pub fn looks_binary_text(text: &str) -> bool {
    let _ = text;
    unimplemented!("packet P5")
}

/// Minified-file heuristic for `js mjs cjs css` (extension lower-cased by the caller or here).
pub fn looks_minified(extension: &str, text: &str) -> bool {
    let _ = (extension, text);
    unimplemented!("packet P5")
}

/// True for names matching `\.(?:min|bundle)\.[^.]+$` (case-insensitive).
pub fn is_generated_name(file_name: &str) -> bool {
    let _ = file_name;
    unimplemented!("packet P5")
}
