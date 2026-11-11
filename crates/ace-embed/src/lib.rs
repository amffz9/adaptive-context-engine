//! Embedding (boundary part: model runtime). Calls nothing but `ace-core`.
//!
//! Skeleton only. Milestone 3 adds the fake embedder, the model registry use and the runtime
//! chosen by the bake-off (each runtime a Cargo feature).

pub mod fake;
pub mod files;

/// Why an embedding call failed.
#[derive(Debug)]
pub struct EmbedError(pub String);

/// Turns text into vectors. One implementation per runtime.
pub trait Embedder {
    /// Length of every vector this embedder returns.
    fn dimension(&self) -> usize;
    /// Embeds documents (symbols), applying the model's document prefix.
    fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError>;
    /// Embeds one query, applying the model's query prefix.
    fn embed_query(&self, text: &str) -> Result<Vec<f32>, EmbedError>;
}
