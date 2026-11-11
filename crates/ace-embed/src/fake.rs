//! The fake embedder (contract `plans/rust-port/contracts/embeddings.md` section 3.3): SHA-1 of
//! each ASCII token, f64 terms rounded to f32 per token, then L2-normalised. Bit-exact with the
//! oracle's `createFakeEmbedder`; conformance table `examples/embeddings/fake-vectors.json`.
//!
//! Signature stub written by packet M3-0; the behaviour, and the `Embedder` implementation once
//! M3-A has reshaped the trait (section 3.1), are packet M3-A's.

/// The deterministic test embedder. Model `"fake"`, `max_chars() = 800`, no prefix, no
/// truncation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeEmbedder {
    dim: usize,
}

impl FakeEmbedder {
    /// A fake producing `dim`-wide vectors (the CLI uses 16).
    pub fn new(dim: usize) -> FakeEmbedder {
        FakeEmbedder { dim }
    }

    /// Vector width.
    pub fn dimension(&self) -> usize {
        self.dim
    }

    /// One text's vector (section 3.3 steps 1-5).
    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        let _ = text;
        unimplemented!("M3-A: FakeEmbedder::embed_one (contract section 3.3)")
    }
}
