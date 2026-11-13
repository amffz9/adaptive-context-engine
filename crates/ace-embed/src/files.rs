//! Model files on disk (contract `plans/rust-port/contracts/embeddings.md` sections 2.3, 3.1,
//! 15.1): the files a runtime needs for a registry model, the existence check `load` runs before
//! any runtime, and the `model file not found` detail.
//!
//! Layout is transformers.js's for revision `main`: `<cache>/<repo>/<file>`, so a cache populated
//! by the Node build serves the Rust build and the reverse.

use ace_core::embedding::EmbedModel;
use std::path::{Path, PathBuf};

/// Suffix of an ONNX external-weights file (BAAI's `onnx/model_quantized.onnx_data`).
const EXTERNAL_DATA_SUFFIX: &str = "_data";

/// The files, relative to `<cache>/<repo>/`, a runtime that loads `model_file` (the model's
/// `quantized_model` or `full_model`) needs for `model`, in check order: the model's `files`
/// (an external-weights entry only when it belongs to `model_file`), then `model_file`.
pub fn required_files(model: &EmbedModel, model_file: &'static str) -> Vec<&'static str> {
    let mut files: Vec<&'static str> = model
        .files
        .iter()
        .copied()
        .filter(|file| match file.strip_suffix(EXTERNAL_DATA_SUFFIX) {
            Some(weights_of) if file.ends_with(".onnx_data") => weights_of == model_file,
            _ => true,
        })
        .collect();
    files.push(model_file);
    files
}

/// `<cache_dir>/<repo>/<file>` for one required file.
pub fn model_file_path(cache_dir: &Path, model: &EmbedModel, file: &str) -> PathBuf {
    let mut path = cache_dir.to_path_buf();
    for part in model.repo.split('/').chain(file.split('/')) {
        path.push(part);
    }
    path
}

/// The path of the first of `files` missing under `<cache_dir>/<repo>/`, if any (absolute when
/// `cache_dir` is, which `model_cache_dir` guarantees).
pub fn first_missing(cache_dir: &Path, model: &EmbedModel, files: &[&str]) -> Option<PathBuf> {
    files
        .iter()
        .map(|file| model_file_path(cache_dir, model, file))
        .find(|path| !path.is_file())
}

/// `model file not found: <absolute path>` (the `Unavailable` detail, section 3.1).
pub fn missing_file_detail(path: &Path) -> String {
    format!("model file not found: {}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_core::embedding::embed_model;

    #[test]
    fn required_files_per_model_file() {
        let arctic = embed_model("Snowflake/snowflake-arctic-embed-xs").unwrap();
        assert_eq!(
            required_files(arctic, arctic.quantized_model),
            [
                "config.json",
                "tokenizer.json",
                "tokenizer_config.json",
                "onnx/model_quantized.onnx"
            ]
        );
        assert_eq!(
            required_files(arctic, arctic.full_model).last(),
            Some(&"onnx/model.onnx")
        );
        let bge = embed_model("BAAI/bge-small-en-v1.5").unwrap();
        assert_eq!(
            required_files(bge, bge.quantized_model),
            [
                "config.json",
                "tokenizer.json",
                "tokenizer_config.json",
                "onnx/model_quantized.onnx_data",
                "onnx/model_quantized.onnx"
            ]
        );
        assert_eq!(
            required_files(bge, bge.full_model),
            [
                "config.json",
                "tokenizer.json",
                "tokenizer_config.json",
                "onnx/model.onnx"
            ]
        );
    }

    #[test]
    fn paths_and_first_missing() {
        let bge = embed_model("BAAI/bge-small-en-v1.5").unwrap();
        let dir = std::env::temp_dir().join(format!("ace-embed-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            model_file_path(&dir, bge, "onnx/model_quantized.onnx"),
            dir.join("onnx-community/bge-small-en-v1.5-ONNX/onnx/model_quantized.onnx")
        );
        let files = required_files(bge, bge.quantized_model);
        assert_eq!(
            first_missing(&dir, bge, &files),
            Some(dir.join("onnx-community/bge-small-en-v1.5-ONNX/config.json"))
        );
        let repo = dir.join(bge.repo);
        std::fs::create_dir_all(repo.join("onnx")).unwrap();
        for file in ["config.json", "tokenizer.json"] {
            std::fs::write(repo.join(file), b"{}").unwrap();
        }
        // A directory with a required file's name does not count.
        std::fs::create_dir_all(repo.join("tokenizer_config.json")).unwrap();
        assert_eq!(
            first_missing(&dir, bge, &files),
            Some(repo.join("tokenizer_config.json"))
        );
        std::fs::remove_dir(repo.join("tokenizer_config.json")).unwrap();
        for file in &files {
            std::fs::write(model_file_path(&dir, bge, file), b"x").unwrap();
        }
        assert_eq!(first_missing(&dir, bge, &files), None);
        assert_eq!(
            missing_file_detail(Path::new(
                "/m/Snowflake/snowflake-arctic-embed-xs/config.json"
            )),
            "model file not found: /m/Snowflake/snowflake-arctic-embed-xs/config.json"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
