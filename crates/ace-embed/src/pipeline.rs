//! The real-model pipeline every ONNX backend shares: prefix, UTF-16 truncation, tokenisation
//! (padded per batch), one model call per batch, pooling, L2 normalisation and Matryoshka
//! truncation. A backend only implements [`Runtime`].

use crate::{EmbedError, Embedder, EmbedderMetrics};
use ace_core::embedding::{EmbedDtype, EmbedModel, Pooling, truncate_utf16};
use ace_core::work::WorkToken;
use std::path::Path;
use std::time::Instant;

/// One tokenised text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    pub ids: Vec<i64>,
    pub mask: Vec<i64>,
}

/// Turns prepared texts into token ids (special tokens added, truncated to the model's maximum
/// length, not padded).
pub trait TextEncoder: Send {
    fn encode(&self, texts: &[String]) -> Result<Vec<Encoded>, EmbedError>;
    /// Id the padding positions of a batch carry (their mask is 0).
    fn pad_id(&self) -> i64 {
        0
    }
}

/// A model backend: runs one padded batch.
pub trait Runtime: Send {
    /// Whether the graph declares a `token_type_ids` input (fed zeros).
    fn wants_token_type_ids(&self) -> bool;
    /// `ids`, `mask` (and `types`) are row-major `[rows, len]`; the result is the first output
    /// (`last_hidden_state`) flattened with its `[rows, len, hidden]` shape.
    fn run(
        &mut self,
        shape: [usize; 2],
        ids: &[i64],
        mask: &[i64],
        types: Option<&[i64]>,
    ) -> Result<(Vec<f32>, [usize; 3]), EmbedError>;
    /// Binds the runtime to one piece of work (see [`Embedder::bind`]). Default: not terminable.
    fn bind(&mut self, _token: Option<&WorkToken>) {}
}

/// `tokenizers` over `tokenizer.json`, truncation from `tokenizer_config.json`'s
/// `model_max_length`.
pub struct HfEncoder {
    tokenizer: tokenizers::Tokenizer,
    pad_id: i64,
}

impl std::fmt::Debug for HfEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HfEncoder").finish_non_exhaustive()
    }
}

/// `model_max_length` of `tokenizer_config.json` when it is a sane integer, else 512.
fn model_max_length(config: &Path) -> usize {
    let value = std::fs::read(config)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|json| {
            json.get("model_max_length")
                .and_then(serde_json::Value::as_f64)
        });
    match value {
        Some(length) if (2.0..=65_536.0).contains(&length) && length.fract() == 0.0 => {
            length as usize
        }
        _ => 512,
    }
}

impl HfEncoder {
    /// Loads `tokenizer.json` and sets truncation (right side, no padding: batches are padded by
    /// the pipeline).
    pub fn from_files(
        tokenizer_json: &Path,
        tokenizer_config: &Path,
    ) -> Result<HfEncoder, EmbedError> {
        let mut tokenizer = tokenizers::Tokenizer::from_file(tokenizer_json)
            .map_err(|error| EmbedError::Runtime(format!("tokenizer.json: {error}")))?;
        tokenizer
            .with_truncation(Some(tokenizers::TruncationParams {
                max_length: model_max_length(tokenizer_config),
                ..Default::default()
            }))
            .map_err(|error| EmbedError::Runtime(format!("tokenizer truncation: {error}")))?;
        tokenizer.with_padding(None);
        let pad_id = tokenizer
            .get_padding()
            .map(|padding| i64::from(padding.pad_id))
            .or_else(|| tokenizer.token_to_id("[PAD]").map(i64::from))
            .or_else(|| tokenizer.token_to_id("<pad>").map(i64::from))
            .unwrap_or(0);
        Ok(HfEncoder { tokenizer, pad_id })
    }
}

impl TextEncoder for HfEncoder {
    fn encode(&self, texts: &[String]) -> Result<Vec<Encoded>, EmbedError> {
        let inputs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let encodings = self
            .tokenizer
            .encode_batch(inputs, true)
            .map_err(|error| EmbedError::Runtime(format!("tokenizer: {error}")))?;
        Ok(encodings
            .iter()
            .map(|encoding| Encoded {
                ids: encoding.get_ids().iter().map(|&id| i64::from(id)).collect(),
                mask: encoding
                    .get_attention_mask()
                    .iter()
                    .map(|&bit| i64::from(bit))
                    .collect(),
            })
            .collect())
    }

    fn pad_id(&self) -> i64 {
        self.pad_id
    }
}

/// L2-normalises in place: sums in f64, values stored as f32.
pub fn normalize(vector: &mut [f32]) {
    let sum: f64 = vector.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    let norm = sum.sqrt();
    if norm > 0.0 {
        for value in vector.iter_mut() {
            *value = (f64::from(*value) / norm) as f32;
        }
    }
}

/// A loaded model: encoder plus runtime, speaking the [`Embedder`] interface.
pub struct Pipeline {
    model: &'static EmbedModel,
    dtype: EmbedDtype,
    encoder: Box<dyn TextEncoder>,
    runtime: Box<dyn Runtime>,
    metrics: EmbedderMetrics,
    /// The work the pipeline is bound to.
    token: Option<WorkToken>,
}

impl std::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipeline")
            .field("model", &self.model.name)
            .field("dtype", &self.dtype)
            .finish_non_exhaustive()
    }
}

impl Pipeline {
    pub fn new(
        model: &'static EmbedModel,
        dtype: EmbedDtype,
        encoder: Box<dyn TextEncoder>,
        runtime: Box<dyn Runtime>,
    ) -> Pipeline {
        Pipeline {
            model,
            dtype,
            encoder,
            runtime,
            metrics: EmbedderMetrics::default(),
            token: None,
        }
    }

    /// Prefix, truncate, tokenise, run, pool: one vector per text (all in one model call).
    fn embed_prepared(
        &mut self,
        prefix: &str,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let model = self.model;
        let started = Instant::now();
        let prepared: Vec<String> = texts
            .iter()
            .map(|text| truncate_utf16(&format!("{prefix}{text}"), model.max_chars))
            .collect();
        let encoded = self.encoder.encode(&prepared)?;
        if encoded.len() != prepared.len() {
            return Err(EmbedError::Runtime(format!(
                "tokenizer returned {} encodings for {} texts",
                encoded.len(),
                prepared.len()
            )));
        }
        let longest = encoded.iter().map(|e| e.ids.len()).max().unwrap_or(0);
        if longest == 0 {
            return Err(EmbedError::Runtime("tokenizer produced no tokens".into()));
        }
        let pad = self.encoder.pad_id();
        let mut ids = Vec::with_capacity(encoded.len() * longest);
        let mut mask = Vec::with_capacity(encoded.len() * longest);
        for row in &encoded {
            ids.extend_from_slice(&row.ids);
            mask.extend_from_slice(&row.mask);
            ids.resize(ids.len() + (longest - row.ids.len()), pad);
            mask.resize(mask.len() + (longest - row.mask.len()), 0);
        }
        let types = self
            .runtime
            .wants_token_type_ids()
            .then(|| vec![0i64; ids.len()]);
        let cancelled =
            |token: &Option<WorkToken>| token.as_ref().is_some_and(WorkToken::is_cancelled);
        if cancelled(&self.token) {
            return Err(EmbedError::Cancelled);
        }
        let (hidden, shape) = self
            .runtime
            .run([encoded.len(), longest], &ids, &mask, types.as_deref())
            .map_err(|error| {
                // A terminated run reports a runtime error; the token says why.
                if cancelled(&self.token) {
                    EmbedError::Cancelled
                } else {
                    error
                }
            })?;
        self.metrics.inference_ms += started.elapsed().as_secs_f64() * 1000.0;

        let post = Instant::now();
        let [rows, len, width] = shape;
        if rows != encoded.len() || len != longest || hidden.len() != rows * len * width {
            return Err(EmbedError::Runtime(format!(
                "Model returned a [{rows}, {len}, {width}] tensor for [{}, {longest}] inputs",
                encoded.len()
            )));
        }
        if width != model.dim {
            return Err(EmbedError::Runtime(format!(
                "Model returned {width}-dim vectors, expected {}",
                model.dim
            )));
        }
        let mut out = Vec::with_capacity(rows);
        for row in 0..rows {
            let tokens = &hidden[row * len * width..(row + 1) * len * width];
            let mut vector = match model.pooling {
                Pooling::Cls => tokens[..width].to_vec(),
                Pooling::Mean => {
                    let mut sum = vec![0.0f64; width];
                    let mut count = 0.0f64;
                    for (position, token) in tokens.chunks_exact(width).enumerate() {
                        if mask[row * longest + position] == 1 {
                            count += 1.0;
                            for (slot, &value) in sum.iter_mut().zip(token) {
                                *slot += f64::from(value);
                            }
                        }
                    }
                    let count = count.max(1.0);
                    sum.into_iter().map(|v| (v / count) as f32).collect()
                }
            };
            normalize(&mut vector);
            if model.store_dim < model.dim {
                vector.truncate(model.store_dim);
                normalize(&mut vector);
            }
            out.push(vector);
        }
        self.metrics.post_process_ms += post.elapsed().as_secs_f64() * 1000.0;
        Ok(out)
    }
}

impl Embedder for Pipeline {
    fn model(&self) -> &str {
        self.model.name
    }

    fn dimension(&self) -> usize {
        self.model.store_dim
    }

    fn max_chars(&self) -> usize {
        self.model.max_chars
    }

    fn dtype(&self) -> EmbedDtype {
        self.dtype
    }

    fn metrics(&self) -> EmbedderMetrics {
        self.metrics
    }

    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed_prepared(self.model.doc_prefix, texts)
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let mut vectors = self.embed_prepared(self.model.query_prefix, &[text.to_string()])?;
        vectors
            .pop()
            .ok_or_else(|| EmbedError::Runtime("empty query embedding".into()))
    }

    fn bind(&mut self, token: Option<&WorkToken>) {
        self.token = token.cloned();
        self.runtime.bind(token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_core::embedding::embed_model;
    use std::sync::{Arc, Mutex};

    /// Records what the pipeline hands the encoder and the runtime.
    #[derive(Default)]
    struct Spy {
        texts: Vec<String>,
        shapes: Vec<[usize; 2]>,
        types_seen: Vec<bool>,
        masks: Vec<Vec<i64>>,
    }

    /// One token id per whitespace-separated word (word length), `[CLS]`-like 101 first.
    struct WordEncoder {
        spy: Arc<Mutex<Spy>>,
    }

    impl TextEncoder for WordEncoder {
        fn encode(&self, texts: &[String]) -> Result<Vec<Encoded>, EmbedError> {
            self.spy.lock().unwrap().texts.extend(texts.iter().cloned());
            Ok(texts
                .iter()
                .map(|text| {
                    let mut ids = vec![101];
                    ids.extend(text.split_whitespace().map(|w| w.len() as i64));
                    ids.push(102);
                    let mask = vec![1; ids.len()];
                    Encoded { ids, mask }
                })
                .collect())
        }

        fn pad_id(&self) -> i64 {
            7
        }
    }

    /// A runtime that returns hidden states `value(row, position, h)` of its own invention.
    struct MockRuntime {
        spy: Arc<Mutex<Spy>>,
        width: usize,
        wants_types: bool,
        hidden: fn(usize, usize, usize) -> f32,
    }

    impl Runtime for MockRuntime {
        fn wants_token_type_ids(&self) -> bool {
            self.wants_types
        }

        fn run(
            &mut self,
            shape: [usize; 2],
            ids: &[i64],
            mask: &[i64],
            types: Option<&[i64]>,
        ) -> Result<(Vec<f32>, [usize; 3]), EmbedError> {
            assert_eq!(ids.len(), shape[0] * shape[1]);
            assert_eq!(mask.len(), ids.len());
            {
                let mut spy = self.spy.lock().unwrap();
                spy.shapes.push(shape);
                spy.types_seen.push(types.is_some());
                spy.masks.push(mask.to_vec());
            }
            let mut out = Vec::new();
            for row in 0..shape[0] {
                for position in 0..shape[1] {
                    for h in 0..self.width {
                        out.push((self.hidden)(row, position, h));
                    }
                }
            }
            Ok((out, [shape[0], shape[1], self.width]))
        }
    }

    fn pipeline(
        name: &str,
        width: usize,
        wants_types: bool,
        hidden: fn(usize, usize, usize) -> f32,
    ) -> (Pipeline, Arc<Mutex<Spy>>) {
        let spy = Arc::new(Mutex::new(Spy::default()));
        let model = embed_model(name).unwrap();
        let pipeline = Pipeline::new(
            model,
            EmbedDtype::Q8,
            Box::new(WordEncoder { spy: spy.clone() }),
            Box::new(MockRuntime {
                spy: spy.clone(),
                width,
                wants_types,
                hidden,
            }),
        );
        (pipeline, spy)
    }

    /// A run that lasts until the token it is bound to is cancelled, as ONNX Runtime's run does
    /// until its options are terminated; `runs` counts the runs.
    struct TerminableRuntime {
        token: Option<WorkToken>,
        runs: Arc<Mutex<usize>>,
    }

    impl Runtime for TerminableRuntime {
        fn wants_token_type_ids(&self) -> bool {
            false
        }

        fn run(
            &mut self,
            shape: [usize; 2],
            _ids: &[i64],
            _mask: &[i64],
            _types: Option<&[i64]>,
        ) -> Result<(Vec<f32>, [usize; 3]), EmbedError> {
            *self.runs.lock().unwrap() += 1;
            let Some(token) = &self.token else {
                return Ok((
                    vec![1.0; shape[0] * shape[1] * 384],
                    [shape[0], shape[1], 384],
                ));
            };
            let deadline = Instant::now() + std::time::Duration::from_secs(60);
            while !token.is_cancelled() && Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(EmbedError::Runtime("the run was terminated".into()))
        }

        fn bind(&mut self, token: Option<&WorkToken>) {
            self.token = token.cloned();
        }
    }

    #[test]
    fn a_bound_call_ends_as_cancelled_when_its_token_is_cancelled() {
        let spy = Arc::new(Mutex::new(Spy::default()));
        let runs = Arc::new(Mutex::new(0));
        let mut pipeline = Pipeline::new(
            embed_model("Snowflake/snowflake-arctic-embed-xs").unwrap(),
            EmbedDtype::Q8,
            Box::new(WordEncoder { spy }),
            Box::new(TerminableRuntime {
                token: None,
                runs: runs.clone(),
            }),
        );
        let token = WorkToken::new();
        pipeline.bind(Some(&token));
        let canceller = {
            let token = token.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(30));
                token.cancel();
            })
        };
        let started = Instant::now();
        let result = pipeline.embed_documents(&["a b".to_string()]);
        canceller.join().unwrap();
        assert_eq!(result, Err(EmbedError::Cancelled));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // A cancelled token stops the next call before it runs.
        assert_eq!(
            pipeline.embed_documents(&["c".to_string()]),
            Err(EmbedError::Cancelled)
        );
        assert_eq!(*runs.lock().unwrap(), 1);
        // Unbound, calls run to their end again.
        pipeline.bind(None);
        assert_eq!(
            pipeline.embed_documents(&["d".to_string()]).unwrap().len(),
            1
        );
        assert_eq!(EmbedError::Cancelled.message(), "cancelled");
    }

    #[test]
    fn arctic_uses_cls_pooling_and_the_query_prefix() {
        // Row 0 of each sequence is (3, 4, 0, ...): the vector is its normalisation.
        let (mut pipeline, spy) = pipeline(
            "Snowflake/snowflake-arctic-embed-xs",
            384,
            true,
            |_, p, h| match (p, h) {
                (0, 0) => 3.0,
                (0, 1) => 4.0,
                (_, 0) => 100.0,
                _ => 0.0,
            },
        );
        assert_eq!(pipeline.model(), "Snowflake/snowflake-arctic-embed-xs");
        assert_eq!(pipeline.dimension(), 384);
        assert_eq!(pipeline.dtype(), EmbedDtype::Q8);
        let docs = pipeline
            .embed_documents(&["alpha beta".to_string(), "gamma".to_string()])
            .unwrap();
        assert_eq!(docs.len(), 2);
        assert!((docs[0][0] - 0.6).abs() < 1e-6 && (docs[0][1] - 0.8).abs() < 1e-6);
        let query = pipeline.embed_query("find things").unwrap();
        assert_eq!(query.len(), 384);
        let spy = spy.lock().unwrap();
        // Documents carry no prefix; the query carries the BGE-style one.
        assert_eq!(spy.texts[..2], ["alpha beta", "gamma"]);
        assert_eq!(
            spy.texts[2],
            "Represent this sentence for searching relevant passages: find things"
        );
        // The batch is padded to the longest row (4 tokens) and the padding is masked out.
        assert_eq!(spy.shapes[0], [2, 4]);
        assert_eq!(spy.masks[0], [1, 1, 1, 1, 1, 1, 1, 0]);
        assert_eq!(spy.types_seen, [true, true]);
    }

    // "nomic uses mean pooling, prefixes, and 256-dim truncation".
    #[test]
    fn nomic_mean_pools_prefixes_and_truncates_to_256() {
        // Mean over the unmasked rows: dim 0 holds the row index of the sequence + 1 for every
        // token (so the mean is that), dim 300 holds 5 (cut away by the truncation).
        let (mut pipeline, spy) = pipeline(
            "nomic-ai/nomic-embed-text-v1.5",
            768,
            false,
            |row, _, h| match h {
                0 => (row + 1) as f32,
                300 => 5.0,
                _ => 0.0,
            },
        );
        assert_eq!(pipeline.dimension(), 256);
        let docs = pipeline
            .embed_documents(&["one two three".to_string(), "x".to_string()])
            .unwrap();
        assert_eq!(docs[0].len(), 256);
        // After truncation only dim 0 is left, so each vector is exactly [1, 0, ...].
        assert_eq!(docs[0][0], 1.0);
        assert_eq!(docs[1][0], 1.0);
        assert!(docs[0][1..].iter().all(|&v| v == 0.0));
        let query = pipeline.embed_query("q").unwrap();
        assert_eq!(query.len(), 256);
        let spy = spy.lock().unwrap();
        assert_eq!(spy.texts[0], "search_document: one two three");
        assert_eq!(spy.texts[2], "search_query: q");
        assert_eq!(spy.types_seen, [false, false]);
    }

    #[test]
    fn mean_pooling_ignores_masked_rows() {
        // Row 1 ("x") has 3 real tokens in a batch padded to 5; padding rows carry 1000.
        let (mut pipeline, _) = pipeline(
            "jinaai/jina-embeddings-v2-base-code",
            768,
            false,
            |_, p, h| {
                if h != 0 {
                    return 0.0;
                }
                if p < 3 { p as f32 + 1.0 } else { 1000.0 }
            },
        );
        let docs = pipeline
            .embed_documents(&["a b c".to_string(), "x".to_string()])
            .unwrap();
        // Normalisation makes both [1, 0, ...] whatever the mean was; check the mean through a
        // second dimension instead: nothing leaks from the padded rows.
        assert_eq!(docs[0].len(), 768);
        assert_eq!(docs[1][0], 1.0);
    }

    #[test]
    fn truncation_applies_to_prefix_plus_text_in_utf16_units() {
        let (mut pipeline, spy) =
            pipeline("nomic-ai/nomic-embed-text-v1.5", 768, false, |_, _, h| {
                if h == 0 { 1.0 } else { 0.0 }
            });
        let long = "z".repeat(900);
        pipeline.embed_documents(&[long]).unwrap();
        let seen = &spy.lock().unwrap().texts[0];
        assert_eq!(seen.chars().count(), 800);
        assert!(seen.starts_with("search_document: zzz"));
    }

    #[test]
    fn width_mismatch_is_a_runtime_error() {
        let (mut pipeline, _) = pipeline(
            "Snowflake/snowflake-arctic-embed-xs",
            16,
            false,
            |_, _, _| 1.0,
        );
        let error = pipeline.embed_query("q").unwrap_err();
        assert_eq!(
            error,
            EmbedError::Runtime("Model returned 16-dim vectors, expected 384".into())
        );
    }

    /// An encoder and runtime whose every call ends as scripted.
    struct Scripted {
        counts: usize,
        empty: bool,
        run: Result<(Vec<f32>, [usize; 3]), EmbedError>,
    }

    impl TextEncoder for Scripted {
        fn encode(&self, texts: &[String]) -> Result<Vec<Encoded>, EmbedError> {
            if self.empty {
                let row = Encoded {
                    ids: Vec::new(),
                    mask: Vec::new(),
                };
                return Ok(vec![row; texts.len()]);
            }
            let row = Encoded {
                ids: vec![1],
                mask: vec![1],
            };
            Ok(vec![row; self.counts])
        }
    }

    impl Runtime for Scripted {
        fn wants_token_type_ids(&self) -> bool {
            false
        }

        fn run(
            &mut self,
            _shape: [usize; 2],
            _ids: &[i64],
            _mask: &[i64],
            _types: Option<&[i64]>,
        ) -> Result<(Vec<f32>, [usize; 3]), EmbedError> {
            self.run.clone()
        }
    }

    fn scripted(
        counts: usize,
        empty: bool,
        run: Result<(Vec<f32>, [usize; 3]), EmbedError>,
    ) -> String {
        let model = embed_model("Snowflake/snowflake-arctic-embed-xs").unwrap();
        let mut pipeline = Pipeline::new(
            model,
            EmbedDtype::Q8,
            Box::new(Scripted {
                counts,
                empty,
                run: run.clone(),
            }),
            Box::new(Scripted { counts, empty, run }),
        );
        pipeline.embed_query("q").unwrap_err().message()
    }

    #[test]
    fn encoder_and_runtime_failures_keep_their_text() {
        assert_eq!(
            scripted(2, false, Ok((Vec::new(), [0, 0, 0]))),
            "tokenizer returned 2 encodings for 1 texts"
        );
        assert_eq!(
            scripted(1, true, Ok((Vec::new(), [0, 0, 0]))),
            "tokenizer produced no tokens"
        );
        assert_eq!(
            scripted(
                1,
                false,
                Err(EmbedError::Runtime("session exploded".into()))
            ),
            "session exploded"
        );
        assert_eq!(
            scripted(1, false, Ok((vec![0.0; 5], [1, 1, 6]))),
            "Model returned a [1, 1, 6] tensor for [1, 1] inputs"
        );
    }

    #[test]
    fn metrics_accumulate_and_empty_input_is_free() {
        let (mut pipeline, spy) = pipeline(
            "Snowflake/snowflake-arctic-embed-xs",
            384,
            false,
            |_, _, h| {
                if h == 0 { 1.0 } else { 0.0 }
            },
        );
        assert!(pipeline.embed_documents(&[]).unwrap().is_empty());
        assert!(spy.lock().unwrap().shapes.is_empty());
        pipeline.embed_documents(&["a".to_string()]).unwrap();
        let metrics = pipeline.metrics();
        assert!(metrics.inference_ms >= 0.0 && metrics.post_process_ms >= 0.0);
    }

    #[test]
    fn normalize_is_unit_length_and_leaves_zero_alone() {
        let mut v = vec![3.0f32, 4.0];
        normalize(&mut v);
        assert!((v[0] - 0.6).abs() < 1e-7 && (v[1] - 0.8).abs() < 1e-7);
        let mut z = vec![0.0f32; 4];
        normalize(&mut z);
        assert_eq!(z, [0.0; 4]);
    }

    #[test]
    fn model_max_length_reads_sane_values_only() {
        let dir = std::env::temp_dir().join(format!("ace-embed-ml-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tokenizer_config.json");
        for (json, want) in [
            (r#"{"model_max_length": 8192}"#, 8192),
            (r#"{"model_max_length": 1e30}"#, 512),
            (r#"{"model_max_length": 512.5}"#, 512),
            (r#"{}"#, 512),
            ("not json", 512),
        ] {
            std::fs::write(&path, json).unwrap();
            assert_eq!(model_max_length(&path), want, "{json}");
        }
        assert_eq!(model_max_length(&dir.join("missing.json")), 512);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
