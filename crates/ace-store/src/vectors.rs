//! Vector rows (`vector_cache`, `symbol_vectors`, schema `ace-rs-3`) and the exact nearest-vector
//! scan. Contract: `plans/rust-port/contracts/embeddings.md` section 4; oracle
//! `src/index-store.ts` (`currentEmbedModel`..`denseCandidates`).
//!
//! Signature stubs written by packet M3-0; the behaviour is packet M3-B's. `EmbeddingStatus` and
//! `Store::embedding_status` stay in `lib.rs`.

use crate::{Store, StoreError, StoreResult};

/// xxh3-128 of an embed text's UTF-8 bytes (16 bytes, the `textHash` column).
pub type TextHash = [u8; 16];

/// A symbol with no vector, with what its embed text is built from (`pending_embed_symbols`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSymbol {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub signature: String,
    pub doc_comment: Option<String>,
    pub relative_path: String,
}

/// One embedded text and the symbols that share it (`write_vector_batch`).
#[derive(Debug, Clone, Copy)]
pub struct VectorGroup<'a> {
    pub hash: TextHash,
    pub vector: &'a [f32],
    pub symbol_ids: &'a [i64],
}

/// Counts of one `write_vector_batch` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BatchOutcome {
    pub embedded: u64,
    pub reused: u64,
}

/// Every linked vector of the current model, row-major in symbol id order.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorMatrix {
    pub dim: usize,
    pub symbol_ids: Vec<i64>,
    pub file_ids: Vec<i64>,
    pub data: Vec<f32>,
}

/// One result of [`nearest`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DenseHit {
    pub symbol_id: i64,
    pub file_id: i64,
    pub similarity: f64,
    pub rank: u32,
}

fn unimplemented_op(name: &str) -> StoreError {
    StoreError::Other(format!(
        "unimplemented: Store::{name} (packet M3-B, contract section 4.3)"
    ))
}

/// xxh3-128 of `text`'s UTF-8 bytes.
pub fn embed_text_hash(text: &str) -> TextHash {
    let _ = text;
    unimplemented!("M3-B: vectors::embed_text_hash (contract section 4.3)")
}

/// The exact scan (section 4.4): similarity summed sequentially in f64, ordered by similarity
/// descending then symbol id ascending, first `k`, `rank = position + 1`.
pub fn nearest(matrix: &VectorMatrix, query: &[f32], k: usize) -> Vec<DenseHit> {
    let _ = (matrix, query, k);
    unimplemented!("M3-B: vectors::nearest (contract section 4.4)")
}

impl Store {
    /// `ensureEmbedModel` and the `embedMaxChars` write.
    pub fn ensure_embed_model(&mut self, model: &str, dim: u32, max_chars: u32) -> StoreResult<()> {
        let _ = (model, dim, max_chars);
        Err(unimplemented_op("ensure_embed_model"))
    }

    /// `--force`: every `symbol_vectors` row and every `vector_cache` row of `model`.
    pub fn clear_vectors(&mut self, model: &str) -> StoreResult<()> {
        let _ = model;
        Err(unimplemented_op("clear_vectors"))
    }

    /// Symbols with no vector, in id order.
    pub fn pending_embed_symbols(&self) -> StoreResult<Vec<PendingSymbol>> {
        Err(unimplemented_op("pending_embed_symbols"))
    }

    /// Phase 1: links the groups already cached; returns the linked symbol count and the indexes
    /// of the groups not cached.
    pub fn link_cached(
        &mut self,
        model: &str,
        dim: u32,
        groups: &[(TextHash, Vec<i64>)],
    ) -> StoreResult<(u64, Vec<usize>)> {
        let _ = (model, dim, groups);
        Err(unimplemented_op("link_cached"))
    }

    /// Phase 2: one transaction per call, with the batch currency check.
    pub fn write_vector_batch(
        &mut self,
        model: &str,
        dim: u32,
        max_chars: u32,
        groups: &[VectorGroup<'_>],
    ) -> StoreResult<BatchOutcome> {
        let _ = (model, dim, max_chars, groups);
        Err(unimplemented_op("write_vector_batch"))
    }

    /// Every linked vector of the current model; `None` when `embedModel` or `embedDim` is absent.
    pub fn load_vector_matrix(&self) -> StoreResult<Option<VectorMatrix>> {
        Err(unimplemented_op("load_vector_matrix"))
    }
}
