//! Model files on disk (contract `plans/rust-port/contracts/embeddings.md` sections 2.3, 3.1,
//! 15.1): the files a runtime needs for a registry model, the existence check `load` runs before
//! any runtime, and the `model file not found` detail.
//!
//! Signature stub written by packet M3-0 (the contract names this module's job but no
//! signatures); the behaviour is packet M3-A's, which may reshape these.

use ace_core::embedding::EmbedModel;
use std::path::{Path, PathBuf};

/// The files, relative to `<cache>/<repo>/`, a runtime that loads `model_file` (the model's
/// `quantized_model` or `full_model`) needs for `model`: the model's `files` and `model_file`.
pub fn required_files(model: &EmbedModel, model_file: &'static str) -> Vec<&'static str> {
    let _ = (model, model_file);
    unimplemented!("M3-A: files::required_files (contract sections 3.1, 3.4)")
}

/// `<cache_dir>/<repo>/<file>` for one required file.
pub fn model_file_path(cache_dir: &Path, model: &EmbedModel, file: &str) -> PathBuf {
    let _ = (cache_dir, model, file);
    unimplemented!("M3-A: files::model_file_path (contract section 2.3)")
}

/// The absolute path of the first of `files` missing under `<cache_dir>/<repo>/`, if any.
pub fn first_missing(cache_dir: &Path, model: &EmbedModel, files: &[&str]) -> Option<PathBuf> {
    let _ = (cache_dir, model, files);
    unimplemented!("M3-A: files::first_missing (contract section 3.1)")
}

/// `model file not found: <absolute path>` (the `Unavailable` detail, section 3.1).
pub fn missing_file_detail(path: &Path) -> String {
    let _ = path;
    unimplemented!("M3-A: files::missing_file_detail (contract section 3.1)")
}
