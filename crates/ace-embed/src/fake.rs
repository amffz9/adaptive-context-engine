//! The fake embedder (contract `plans/rust-port/contracts/embeddings.md` section 3.3): SHA-1 of
//! each ASCII token, f64 terms rounded to f32 per token, then L2-normalised. Bit-exact with the
//! oracle's `createFakeEmbedder`; conformance table `examples/embeddings/fake-vectors.json`.

use crate::{EmbedError, Embedder};
use ace_core::embedding::{EmbedDtype, FAKE_MAX_CHARS, FAKE_MODEL};
use ace_core::text::js_lower;

/// The deterministic test embedder. Model `"fake"`, `max_chars() = 800`, no prefix, no
/// truncation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeEmbedder {
    dim: usize,
    dtype: EmbedDtype,
}

impl FakeEmbedder {
    /// A fake producing `dim`-wide vectors (the CLI uses 16).
    pub fn new(dim: usize) -> FakeEmbedder {
        FakeEmbedder {
            dim,
            dtype: EmbedDtype::Q8,
        }
    }

    /// Echoes `dtype` (the oracle's fake reports the requested precision; vectors are unchanged).
    pub fn with_dtype(mut self, dtype: EmbedDtype) -> FakeEmbedder {
        self.dtype = dtype;
        self
    }

    /// Vector width.
    pub fn dimension(&self) -> usize {
        self.dim
    }

    /// One text's vector (section 3.3 steps 1-5). Every step is sequential f64 arithmetic with the
    /// f32 rounding of a JavaScript `Float32Array` store; no fused or reordered operations.
    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0f32; self.dim];
        let lowered = js_lower(text);
        let mut any_token = false;
        for token in lowered
            .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
            .filter(|token| !token.is_empty())
        {
            any_token = true;
            let digest = sha1_smol::Sha1::from(token.as_bytes()).digest().bytes();
            for (i, slot) in vec.iter_mut().enumerate() {
                let byte = f64::from(digest[i % digest.len()]);
                let term = ((byte / 255.0) * 2.0 - 1.0) * (1 + (i % 3)) as f64;
                *slot = (f64::from(*slot) + term) as f32;
            }
        }
        if !any_token && let Some(first) = vec.first_mut() {
            *first = 1.0;
        }
        let mut sum = 0.0f64;
        for value in &vec {
            let value = f64::from(*value);
            sum += value * value;
        }
        let norm = sum.sqrt();
        if norm > 0.0 {
            for value in &mut vec {
                *value = (f64::from(*value) / norm) as f32;
            }
        }
        vec
    }
}

impl Embedder for FakeEmbedder {
    fn model(&self) -> &str {
        FAKE_MODEL
    }

    fn dimension(&self) -> usize {
        self.dim
    }

    fn max_chars(&self) -> usize {
        FAKE_MAX_CHARS
    }

    fn dtype(&self) -> EmbedDtype {
        self.dtype
    }

    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        Ok(texts.iter().map(|text| self.embed_one(text)).collect())
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        Ok(self.embed_one(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The conformance table: `fake-vectors.json` `fakeVectors` (text, `f32LeHex`).
    const VECTORS: [(&str, &str); 9] = [
        (
            "",
            "0000803f000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "!!!",
            "0000803f000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "Widget",
            "f1e33a3e94c235bdbc8df9be73f537bef506b5becfcda33ef79867bdb26cb93efede5b3d596eae3d7d5ea63e3610e93dec2e8e3d4f05403edcc8c4bed2a7043e",
        ),
        (
            "widget",
            "f1e33a3e94c235bdbc8df9be73f537bef506b5becfcda33ef79867bdb26cb93efede5b3d596eae3d7d5ea63e3610e93dec2e8e3d4f05403edcc8c4bed2a7043e",
        ),
        (
            "capture",
            "25317a3e01b8863e36fc69be401b253eae16f23e3ef0973dc7d58fbd01b8863e2306edbdd2d75ebd807ec33e3af6c03e553c2f3e63b1843e44713f3e72096e3e",
        ),
        (
            "refresh token flow",
            "055cd43dad8abe3ef15b643ec0ef11be4ed8b43e7eb9883dc62d9abdbaa16bbecb2d163f8c6bd23d2dc197bee1fedf3d8625fb3d7a067fbef5fe4fbe83f7103e",
        ),
        (
            "get_users v2",
            "492793bd331211bf9369bbbeac8a143ed8b131bd046508bf4e21453ebc96263d795a873e9f7b9bbdbd96a63d41124c3e9f7b1b3ec0933f3e6245853cc58df13d",
        ),
        (
            "Café naïve",
            "f0235b3c5f76013f5c520f3fb850f13d609365bc0d2f593e4924f9bd4e5b42be56b4413ec5e0393e267d693e9566cfbd94a9e1bd96664fbe1bd0bcbed17ccb3c",
        ),
        (
            "function refreshTokenFlow function refreshTokenFlow()\n\nauth.ts",
            "c473aebb5dd204bebdc8f9b1ca34ca3cbb4c873ed28526bd18ac95bd1488253ebfe3ed3e99b98f3d5066b4bd478833bfca2bcebb1abe8dbec619563ee9b549be",
        ),
    ];

    const TABLE: &str =
        include_str!("../../../plans/rust-port/contracts/examples/embeddings/fake-vectors.json");

    fn f32_le_hex(vec: &[f32]) -> String {
        vec.iter()
            .flat_map(|value| value.to_le_bytes())
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[test]
    fn conformance_vectors_match_bit_for_bit() {
        let fake = FakeEmbedder::new(16);
        for (text, hex) in VECTORS {
            assert!(
                TABLE.contains(&format!("\"f32LeHex\": \"{hex}\"")),
                "table row for {text:?} not in fake-vectors.json"
            );
            assert_eq!(f32_le_hex(&fake.embed_one(text)), hex, "text {text:?}");
        }
    }

    #[test]
    fn fake_embedder_is_deterministic_and_normalized() {
        // embeddings.test.mjs "fake embedder is deterministic and normalized" (oracle default 8).
        let mut a = FakeEmbedder::new(8);
        let mut b = FakeEmbedder::new(8);
        let v1 = a.embed_documents(&["parse the file".to_string()]).unwrap();
        let v2 = b.embed_query("parse the file").unwrap();
        assert_eq!(v1[0].len(), 8);
        assert_eq!(v1[0], v2);
        let norm: f64 = v2
            .iter()
            .map(|v| f64::from(*v) * f64::from(*v))
            .sum::<f64>();
        assert!((norm.sqrt() - 1.0).abs() < 1e-5);
        let other = a.embed_query("something else entirely").unwrap();
        assert_ne!(v2, other);
        let sixteen = FakeEmbedder::new(16);
        assert_eq!(Embedder::dimension(&sixteen), 16);
        assert_eq!(sixteen.model(), "fake");
        assert_eq!(sixteen.max_chars(), 800);
    }

    #[test]
    fn no_prefix_and_no_truncation() {
        let mut fake = FakeEmbedder::new(16);
        let long = format!("{} tail", "x".repeat(900));
        let documents = fake
            .embed_documents(&[long.clone(), "capture".into()])
            .unwrap();
        assert_eq!(documents[0], fake.embed_one(&long));
        assert_ne!(documents[0], fake.embed_one(&"x".repeat(900)));
        assert_eq!(documents[1], fake.embed_query("capture").unwrap());
        // `K` (U+212A KELVIN SIGN) lowers to ASCII `k`.
        assert_eq!(fake.embed_one("\u{212A}ey"), fake.embed_one("key"));
        // A lone high surrogate after truncation is U+FFFD: a separator like any non-ASCII char.
        assert_eq!(fake.embed_one("a \u{FFFD}"), fake.embed_one("a"));
    }
}
