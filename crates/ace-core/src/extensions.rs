//! Supported file extensions. Contract: `plans/rust-port/contracts/core-text.md`. Packet P1.

/// Every extension the oracle parses (`parser.ts:19-48`).
pub const SUPPORTED_EXTENSIONS: [&str; 28] = [
    "cs", "html", "htm", "css", "scss", "json", "php", "phtml", "ts", "tsx", "js", "jsx", "mjs",
    "cjs", "py", "sh", "bash", "zsh", "rs", "go", "java", "cpp", "cc", "cxx", "hpp", "hh", "hxx",
    "h",
];

/// Indexed as files with no symbols.
pub const RAW_TEXT_EXTENSIONS: [&str; 3] = ["sql", "yaml", "yml"];

/// Extensions scanned for `#define` macro seeds (`index-store.ts:1006`); `c` has no language.
pub const C_FAMILY_EXTENSIONS: [&str; 8] = ["c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx"];

/// True for a lower-case extension in [`SUPPORTED_EXTENSIONS`] or [`RAW_TEXT_EXTENSIONS`].
pub fn is_supported_extension(extension: &str) -> bool {
    SUPPORTED_EXTENSIONS.contains(&extension) || RAW_TEXT_EXTENSIONS.contains(&extension)
}

/// Text after the last `.` of the whole path string, lower-cased (`util.ts getExtension`).
pub fn extension_of(path: &str) -> String {
    let _ = path;
    unimplemented!("packet P1")
}
