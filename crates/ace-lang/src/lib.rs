//! Extraction (boundary part: tree-sitter). Calls nothing but `ace-core`.

// Library code returns errors and leaves printing to the front end (docs/code-standards.md).
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

pub mod macros;
mod registry;

// Extraction internals.
mod c_soft;
mod cpp;
mod doc_comments;
mod host;
mod imports;
mod kotlin_soft;
mod module_imports;
mod placeholders;
mod preproc;
mod references;
mod signatures;
mod symbols;
mod tables;
mod tree;

pub use registry::{
    Extraction, LanguageId, extract, extract_file, has_language, language_for_extension,
};
