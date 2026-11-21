//! Vector rows (`vector_cache`, `symbol_vectors`, schema `ace-rs-3`), relinking on symbol insert
//! and the exact nearest-vector scan.
//!
//! `EmbeddingStatus` and `Store::embedding_status` stay in `lib.rs`.

use crate::{Generation, Store, StoreError, StoreResult, sql};
use ace_core::SymbolInfo;
use ace_core::embedding::{build_embed_text, embed_model, parse_embed_dtype, vector_cache_model};
use ace_core::text::js_number;
use rusqlite::{OptionalExtension, params};
use std::cmp::Ordering;
use std::collections::HashMap;

/// xxh3-128 of an embed text's UTF-8 bytes (16 bytes, the `textHash` column).
pub type TextHash = [u8; 16];

/// Meta keys.
pub(crate) const META_EMBED_MODEL: &str = "embedModel";
pub(crate) const META_EMBED_DIM: &str = "embedDim";
pub(crate) const META_EMBED_DTYPE: &str = "embedDtype";
pub(crate) const META_EMBED_MAX_CHARS: &str = "embedMaxChars";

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

/// A matrix with the generation of the snapshot it was decoded from.
#[derive(Debug, Clone, PartialEq)]
pub struct GenerationMatrix {
    pub matrix: VectorMatrix,
    /// `None` when the index has no generation: such a matrix must not be kept.
    pub generation: Option<Generation>,
}

/// What [`Store::load_vector_matrix_unless`] found.
#[derive(Debug, Clone, PartialEq)]
pub enum MatrixRead {
    /// The generation is still the one the caller keeps a matrix for.
    Unchanged,
    /// Decoded afresh, with the generation of its snapshot.
    Decoded(GenerationMatrix),
    /// The index has no vectors of a current model.
    NoVectors,
}

/// One result of [`nearest`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DenseHit {
    pub symbol_id: i64,
    pub file_id: i64,
    pub similarity: f64,
    pub rank: u32,
}

/// xxh3-128 of `text`'s UTF-8 bytes, big-endian (the digest's canonical byte order).
pub fn embed_text_hash(text: &str) -> TextHash {
    xxhash_rust::xxh3::xxh3_128(text.as_bytes()).to_be_bytes()
}

/// `vec` as `dim × f32` little-endian bytes (the `vec` column).
pub fn vector_to_blob(vector: &[f32]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(vector.len() * 4);
    for value in vector {
        blob.extend_from_slice(&value.to_le_bytes());
    }
    blob
}

/// The inverse of [`vector_to_blob`]; `None` when the length is not a multiple of 4.
pub fn blob_to_vector(blob: &[u8]) -> Option<Vec<f32>> {
    if !blob.len().is_multiple_of(4) {
        return None;
    }
    Some(
        blob.as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect(),
    )
}

/// Dot product: products of two f32 values (exact in f64) summed sequentially from 0.
fn dot(query: &[f32], row: &[f32]) -> f64 {
    let mut sum = 0.0f64;
    for (q, r) in query.iter().zip(row) {
        sum += f64::from(*q) * f64::from(*r);
    }
    sum
}

/// Similarity descending (`-0 == 0`), then symbol id
/// ascending. A NaN similarity sorts after every number.
fn hit_order(a: &DenseHit, b: &DenseHit) -> Ordering {
    let by_similarity = if a.similarity == b.similarity {
        Ordering::Equal
    } else {
        match (a.similarity.is_nan(), b.similarity.is_nan()) {
            (false, false) => b.similarity.total_cmp(&a.similarity),
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (true, true) => Ordering::Equal,
        }
    };
    by_similarity.then(a.symbol_id.cmp(&b.symbol_id))
}

/// The exact scan: similarity summed sequentially in f64, ordered by similarity
/// descending then symbol id ascending, first `k`, `rank = position + 1`. Empty when `k` is 0,
/// the matrix has no rows, or `query` is not `matrix.dim` wide (the engine reports that first).
pub fn nearest(matrix: &VectorMatrix, query: &[f32], k: usize) -> Vec<DenseHit> {
    let rows = matrix.symbol_ids.len();
    if k == 0 || rows == 0 || query.len() != matrix.dim || matrix.data.len() != rows * matrix.dim {
        return Vec::new();
    }
    let mut hits: Vec<DenseHit> = (0..rows)
        .map(|i| DenseHit {
            symbol_id: matrix.symbol_ids[i],
            file_id: matrix.file_ids[i],
            similarity: dot(query, &matrix.data[i * matrix.dim..(i + 1) * matrix.dim]),
            rank: 0,
        })
        .collect();
    if k < hits.len() {
        hits.select_nth_unstable_by(k - 1, hit_order);
        hits.truncate(k);
    }
    hits.sort_unstable_by(hit_order);
    for (position, hit) in hits.iter_mut().enumerate() {
        hit.rank = u32::try_from(position + 1).unwrap_or(u32::MAX);
    }
    hits
}

/// What relinking needs: the current model, its width as stored (parsed with `js_number`, compared
/// numerically) and the text limit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RelinkConfig {
    model: String,
    dim: f64,
    max_chars: usize,
}

/// A relink configuration with, for bulk builds, every cached `hash -> vector id` of the
/// current `(model, dim)` preloaded.
#[derive(Debug)]
pub(crate) struct Relinker {
    config: RelinkConfig,
    preloaded: Option<HashMap<TextHash, i64>>,
}

/// A JavaScript number used as a `String.prototype.slice` end: truncated toward zero; negative
/// limits (never written by `ace`) keep nothing.
fn js_limit(value: f64) -> usize {
    if value.is_nan() || value <= 0.0 {
        0
    } else {
        // `as` saturates, so `Infinity` keeps everything.
        value.trunc() as usize
    }
}

fn hash_from_column(blob: &[u8]) -> Option<TextHash> {
    TextHash::try_from(blob).ok()
}

impl Store {
    /// `embedModel` and `embedDim` (`js_number`, `None` unless finite).
    pub(crate) fn current_embed_model(&self) -> StoreResult<(Option<String>, Option<f64>)> {
        let model = self.get_meta(META_EMBED_MODEL)?;
        let dim = self
            .get_meta(META_EMBED_DIM)?
            .map(|raw| js_number(&raw))
            .filter(|dim| dim.is_finite());
        Ok((model, dim))
    }

    /// `embedDtype`; indexes written before dtype selection hold q8 vectors.
    pub(crate) fn current_embed_dtype(&self) -> StoreResult<String> {
        Ok(self
            .get_meta(META_EMBED_DTYPE)?
            .unwrap_or_else(|| "q8".to_string()))
    }

    /// Reads the relink configuration from meta (no caching).
    fn read_relink_config(&self) -> StoreResult<Option<RelinkConfig>> {
        // A root never embedded stops here: one meta read, nothing hashed on insert.
        let Some(model) = self.get_meta(META_EMBED_MODEL)? else {
            return Ok(None);
        };
        let Some(dim) = self
            .get_meta(META_EMBED_DIM)?
            .map(|raw| js_number(&raw))
            .filter(|dim| dim.is_finite())
        else {
            return Ok(None);
        };
        // Indexes embedded before `embedMaxChars` was recorded used the model's limit.
        let max_chars = match self.get_meta(META_EMBED_MAX_CHARS)? {
            Some(raw) => Some(js_number(&raw)),
            None => embed_model(&model).map(|entry| entry.max_chars as f64),
        };
        Ok(match max_chars {
            Some(max_chars) if max_chars.is_finite() => Some(RelinkConfig {
                // The cache key carries a non-q8 dtype (`vector_cache_model`).
                model: vector_cache_model(
                    &model,
                    parse_embed_dtype(&self.current_embed_dtype()?).unwrap_or_default(),
                ),
                dim,
                max_chars: js_limit(max_chars),
            }),
            _ => None,
        })
    }

    /// The relink configuration of the current write session, read once and cached until the
    /// next transaction starts or a vector write invalidates it.
    pub(crate) fn relink_config(&self) -> StoreResult<Option<RelinkConfig>> {
        if let Some(cached) = self.relink.borrow().as_ref() {
            return Ok(cached.clone());
        }
        let config = self.read_relink_config()?;
        *self.relink.borrow_mut() = Some(config.clone());
        Ok(config)
    }

    /// Forgets the cached relink configuration.
    pub(crate) fn invalidate_relink(&self) {
        *self.relink.borrow_mut() = None;
    }

    /// The relinker for one incremental write: one cache lookup per inserted symbol.
    pub(crate) fn incremental_relinker(&self) -> StoreResult<Option<Relinker>> {
        Ok(self.relink_config()?.map(|config| Relinker {
            config,
            preloaded: None,
        }))
    }

    /// The relinker for a bulk build: every cached vector id of the current `(model, dim)` loaded
    /// into a map once. `None` (and nothing read beyond one meta key) when the root has no model.
    pub(crate) fn bulk_relinker(&self) -> StoreResult<Option<Relinker>> {
        let Some(config) = self.relink_config()? else {
            return Ok(None);
        };
        let mut preloaded = HashMap::new();
        {
            let mut statement = self.stmt(sql::VECTOR_IDS_OF_MODEL)?;
            let mut rows = statement.query(params![config.model, config.dim])?;
            while let Some(row) = rows.next()? {
                if let Some(hash) =
                    hash_from_column(row.get_ref(0)?.as_blob().map_err(rusqlite::Error::from)?)
                {
                    preloaded.insert(hash, row.get::<_, i64>(1)?);
                }
            }
        }
        Ok(Some(Relinker {
            config,
            preloaded: Some(preloaded),
        }))
    }

    /// Links the just-inserted symbol `symbol_id` to the cached vector of its
    /// current embed text, when there is one.
    pub(crate) fn relink_symbol(
        &self,
        relinker: &Relinker,
        symbol_id: i64,
        symbol: &SymbolInfo,
        relative_path: &str,
    ) -> StoreResult<()> {
        let config = &relinker.config;
        let text = build_embed_text(
            symbol.kind.as_str(),
            &symbol.name,
            &symbol.signature,
            symbol.doc_comment.as_deref(),
            relative_path,
            config.max_chars,
        );
        let hash = embed_text_hash(&text);
        let vector_id = match &relinker.preloaded {
            Some(map) => map.get(&hash).copied(),
            None => self
                .stmt(sql::VECTOR_ID_BY_HASH)?
                .query_row(params![config.model, config.dim, &hash[..]], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?,
        };
        if let Some(vector_id) = vector_id {
            self.stmt(sql::LINK_SYMBOL_VECTOR)?
                .execute(params![symbol_id, vector_id])?;
        }
        Ok(())
    }

    /// Sets the embed model and the `embedMaxChars` meta value in one transaction: a different
    /// model or width drops every `symbol_vectors` row (other models' cached vectors stay, never
    /// read).
    pub fn ensure_embed_model(&mut self, model: &str, dim: u32, max_chars: u32) -> StoreResult<()> {
        self.ensure_embed_model_dtype(model, "q8", dim, max_chars)
    }

    /// [`Store::ensure_embed_model`] with the model's precision: a different dtype is a different
    /// vector identity, so every link is dropped (the other dtype's `vector_cache` rows stay).
    pub fn ensure_embed_model_dtype(
        &mut self,
        model: &str,
        dtype: &str,
        dim: u32,
        max_chars: u32,
    ) -> StoreResult<()> {
        let result = self.write(|store| {
            let (current_model, current_dim) = store.current_embed_model()?;
            let current_dtype = store.current_embed_dtype()?;
            if current_model.as_deref() != Some(model)
                || current_dim != Some(f64::from(dim))
                || current_dtype != dtype
            {
                store
                    .stmt(sql::SET_META)?
                    .execute(params![META_EMBED_DTYPE, dtype])?;
                store.stmt(sql::DELETE_ALL_SYMBOL_VECTORS)?.execute([])?;
                store
                    .stmt(sql::SET_META)?
                    .execute(params![META_EMBED_MODEL, model])?;
                store
                    .stmt(sql::SET_META)?
                    .execute(params![META_EMBED_DIM, dim.to_string()])?;
            }
            store
                .stmt(sql::SET_META)?
                .execute(params![META_EMBED_MAX_CHARS, max_chars.to_string()])?;
            Ok(())
        });
        self.invalidate_relink();
        result
    }

    /// `--force`: every `symbol_vectors` row and every `vector_cache` row of `model` (all widths).
    pub fn clear_vectors(&mut self, model: &str) -> StoreResult<()> {
        let result = self.write(|store| {
            store.stmt(sql::DELETE_ALL_SYMBOL_VECTORS)?.execute([])?;
            store.stmt(sql::DELETE_MODEL_VECTORS)?.execute([model])?;
            Ok(())
        });
        self.invalidate_relink();
        result
    }

    /// Symbols with no vector, in id order.
    pub fn pending_embed_symbols(&self) -> StoreResult<Vec<PendingSymbol>> {
        self.embed_symbols(sql::PENDING_EMBED_SYMBOLS)
    }

    /// Every symbol with its embed-text parts, in id order (`ace benchmark` samples these).
    pub fn all_embed_symbols(&self) -> StoreResult<Vec<PendingSymbol>> {
        self.embed_symbols(sql::ALL_EMBED_SYMBOLS)
    }

    fn embed_symbols(&self, query: &'static str) -> StoreResult<Vec<PendingSymbol>> {
        let mut statement = self.stmt(query)?;
        let rows = statement.query_map([], |row| {
            Ok(PendingSymbol {
                id: row.get(0)?,
                kind: row.get(1)?,
                name: row.get(2)?,
                signature: row.get(3)?,
                doc_comment: row.get(4)?,
                relative_path: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Phase 1: links the groups already cached for `(model, dim)`, in one transaction. Returns
    /// the number of symbols linked and the indexes of the groups not cached. A symbol deleted
    /// since the pending list was read is not linked and not counted.
    pub fn link_cached(
        &mut self,
        model: &str,
        dim: u32,
        groups: &[(TextHash, Vec<i64>)],
    ) -> StoreResult<(u64, Vec<usize>)> {
        let result = self.write(|store| {
            let mut lookup = store.stmt(sql::VECTOR_ID_BY_HASH)?;
            let mut link = store.stmt(sql::LINK_EXISTING_SYMBOL_VECTOR)?;
            let mut linked = 0u64;
            let mut uncached = Vec::new();
            for (index, (hash, symbol_ids)) in groups.iter().enumerate() {
                let vector_id: Option<i64> = lookup
                    .query_row(params![model, dim, &hash[..]], |row| row.get(0))
                    .optional()?;
                match vector_id {
                    Some(vector_id) => {
                        for symbol_id in symbol_ids {
                            linked += link.execute(params![symbol_id, vector_id])? as u64;
                        }
                    }
                    None => uncached.push(index),
                }
            }
            Ok((linked, uncached))
        });
        self.invalidate_relink();
        result
    }

    /// Phase 2, one transaction per call: caches each group's vector, then links each of its
    /// symbols whose current embed text (with `max_chars`) still hashes to the group's hash; the
    /// first linked symbol of a group counts as `embedded`, later ones as `reused`. A symbol that
    /// is gone or changed stays pending.
    pub fn write_vector_batch(
        &mut self,
        model: &str,
        dim: u32,
        max_chars: u32,
        groups: &[VectorGroup<'_>],
    ) -> StoreResult<BatchOutcome> {
        let result = self.write(|store| {
            let mut upsert = store.stmt(sql::UPSERT_VECTOR)?;
            let mut current = store.stmt(sql::CURRENT_EMBED_SOURCE)?;
            let mut link = store.stmt(sql::LINK_SYMBOL_VECTOR)?;
            let mut outcome = BatchOutcome::default();
            for group in groups {
                if group.vector.len() != dim as usize {
                    return Err(StoreError::Other(format!(
                        "Embedder returned a {}-dim vector; expected {dim}",
                        group.vector.len()
                    )));
                }
                let vector_id: i64 = upsert.query_row(
                    params![model, dim, &group.hash[..], vector_to_blob(group.vector)],
                    |row| row.get(0),
                )?;
                let mut first = true;
                for symbol_id in group.symbol_ids {
                    let source = current
                        .query_row([symbol_id], |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, Option<String>>(3)?,
                                row.get::<_, String>(4)?,
                            ))
                        })
                        .optional()?;
                    let Some((name, kind, signature, doc_comment, relative_path)) = source else {
                        continue;
                    };
                    let text = build_embed_text(
                        &kind,
                        &name,
                        &signature,
                        doc_comment.as_deref(),
                        &relative_path,
                        max_chars as usize,
                    );
                    if embed_text_hash(&text) != group.hash {
                        continue;
                    }
                    link.execute(params![symbol_id, vector_id])?;
                    if first {
                        outcome.embedded += 1;
                    } else {
                        outcome.reused += 1;
                    }
                    first = false;
                }
            }
            Ok(outcome)
        });
        self.invalidate_relink();
        result
    }

    /// Every linked vector of the current model, in symbol id order, read in one snapshot; `None`
    /// when `embedModel` or `embedDim` is absent. A blob of the wrong length is an error naming
    /// `ace embed --force`.
    pub fn load_vector_matrix(&self) -> StoreResult<Option<VectorMatrix>> {
        self.read(Store::decode_vector_matrix)
    }

    /// [`Store::load_vector_matrix`] with the [`Generation`] read in the same transaction (the
    /// caller's, when one is open).
    pub fn load_vector_matrix_at(&self) -> StoreResult<Option<GenerationMatrix>> {
        self.read(|store| {
            let generation = store.vector_generation()?;
            Ok(store
                .decode_vector_matrix()?
                .map(|matrix| GenerationMatrix { matrix, generation }))
        })
    }

    /// The matrix unless the index's generation is still `kept` (a host keeps a decoded matrix
    /// with the generation it was read at). The generation and the matrix come from one read
    /// transaction (the caller's, when one is open).
    pub fn load_vector_matrix_unless(&self, kept: Option<&Generation>) -> StoreResult<MatrixRead> {
        self.read(|store| {
            let generation = store.vector_generation()?;
            if generation.is_some() && generation.as_ref() == kept {
                return Ok(MatrixRead::Unchanged);
            }
            Ok(match store.decode_vector_matrix()? {
                Some(matrix) => MatrixRead::Decoded(GenerationMatrix { matrix, generation }),
                None => MatrixRead::NoVectors,
            })
        })
    }

    fn decode_vector_matrix(&self) -> StoreResult<Option<VectorMatrix>> {
        let (Some(_), Some(dim)) = self.current_embed_model()? else {
            return Ok(None);
        };
        let dim = js_limit(dim);
        let width = dim * 4;
        let mut matrix = VectorMatrix {
            dim,
            symbol_ids: Vec::new(),
            file_ids: Vec::new(),
            data: Vec::new(),
        };
        let mut statement = self.stmt(sql::VECTOR_MATRIX)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let symbol_id: i64 = row.get(0)?;
            let blob = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
            if blob.len() != width {
                return Err(StoreError::Other(format!(
                    "vector row for symbol {symbol_id} has {} bytes; expected {width}; run \"ace embed --force\"",
                    blob.len()
                )));
            }
            matrix.symbol_ids.push(symbol_id);
            matrix.file_ids.push(row.get(1)?);
            matrix.data.extend(
                blob.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b)),
            );
        }
        Ok(Some(matrix))
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn blob_round_trip_is_little_endian() {
        let vector = [1.0f32, -0.5, f32::MIN_POSITIVE, 0.1];
        let blob = vector_to_blob(&vector);
        assert_eq!(&blob[..4], &[0x00, 0x00, 0x80, 0x3f]);
        assert_eq!(blob_to_vector(&blob).unwrap(), vector);
        assert_eq!(blob_to_vector(&blob[..3]), None);
    }

    #[test]
    fn js_limit_truncates() {
        assert_eq!(js_limit(800.0), 800);
        assert_eq!(js_limit(24.9), 24);
        assert_eq!(js_limit(-3.0), 0);
        assert_eq!(js_limit(f64::INFINITY), usize::MAX);
    }
}
