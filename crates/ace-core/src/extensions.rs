//! Supported file extensions.

use crate::text::js_lower;

/// Every extension with a language parser.
pub const SUPPORTED_EXTENSIONS: [&str; 32] = [
    "cs", "html", "htm", "css", "scss", "json", "php", "phtml", "ts", "tsx", "js", "jsx", "mjs",
    "cjs", "py", "sh", "bash", "zsh", "rs", "go", "java", "kt", "kts", "c", "cpp", "cc", "cxx",
    "hpp", "hh", "hxx", "h", "svelte",
];

/// Indexed as files with no symbols.
pub const RAW_TEXT_EXTENSIONS: [&str; 3] = ["sql", "yaml", "yml"];

/// Extensions scanned for `#define` macro seeds and extracted with the C++ grammar.
pub const C_FAMILY_EXTENSIONS: [&str; 8] = ["c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx"];

/// True for a lower-case extension in [`SUPPORTED_EXTENSIONS`] or [`RAW_TEXT_EXTENSIONS`].
pub fn is_supported_extension(extension: &str) -> bool {
    SUPPORTED_EXTENSIONS.contains(&extension) || RAW_TEXT_EXTENSIONS.contains(&extension)
}

/// Text after the last `.` of the whole path string, lower-cased.
pub fn extension_of(path: &str) -> String {
    match path.rfind('.') {
        Some(dot) => js_lower(&path[dot + 1..]),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_sizes_and_membership() {
        assert_eq!(SUPPORTED_EXTENSIONS.len(), 32);
        assert_eq!(RAW_TEXT_EXTENSIONS, ["sql", "yaml", "yml"]);
        assert_eq!(C_FAMILY_EXTENSIONS.len(), 8);
        for ext in SUPPORTED_EXTENSIONS
            .iter()
            .chain(RAW_TEXT_EXTENSIONS.iter())
        {
            assert!(is_supported_extension(ext), "{ext}");
        }
        for ext in C_FAMILY_EXTENSIONS {
            assert!(is_supported_extension(ext), "{ext}");
        }
        assert!(!is_supported_extension("md"));
        assert!(!is_supported_extension(""));
        // Lower-case input only: the caller lower-cases with `extension_of`.
        assert!(!is_supported_extension("TS"));
    }

    #[test]
    fn extension_of_uses_the_last_dot_of_the_whole_path() {
        assert_eq!(extension_of("a.d/file"), "d/file");
        assert_eq!(extension_of("src/Foo.TS"), "ts");
        // Upper-case `.C` (C++ by convention) folds to `c` here; `ace_lang::extract_file` reads the
        // case from the path.
        assert_eq!(extension_of("src/legacy.C"), "c");
        assert_eq!(extension_of("archive.tar.GZ"), "gz");
        assert_eq!(extension_of("Makefile"), "");
        assert_eq!(extension_of("trailing."), "");
        assert_eq!(extension_of(".bashrc"), "bashrc");
        assert_eq!(extension_of(""), "");
    }
}
