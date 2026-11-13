//! Extraction (boundary part: tree-sitter). Calls nothing but `ace-core`.
//! Contracts: `plans/rust-port/contracts/extraction.md` and `macros.md`.
//!
//! Module ownership: `macros` is packet P2; every other module is packet P3 (a P3 module may
//! declare child modules in files P3 owns). The module list below is owned by C0.

// Library code returns errors and leaves printing to the front end (docs/code-standards.md).
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

pub mod macros;
mod registry;

// Extraction internals (packet P3). Each starts empty; P3 fills them in.
mod cpp;
mod doc_comments;
mod imports;
mod references;
mod signatures;
mod symbols;
mod tables;
mod tree;

pub use registry::{Extraction, LanguageId, extract, has_language, language_for_extension};
