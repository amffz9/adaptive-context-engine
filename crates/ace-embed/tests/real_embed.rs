#![expect(
    clippy::disallowed_methods,
    reason = "tests take their switches from the environment"
)]
//! Real-model smoke test: runs only with `ACE_TEST_REAL_EMBED=1` and a runtime feature (`cargo test
//! -p ace-embed --features runtime-ort`). Downloads the default model into `ACE_MODEL_CACHE` (or a
//! scratch directory under the system temp directory) on first use.
#![cfg(feature = "runtime-ort")]

use ace_core::embedding::{DEFAULT_EMBED_MODEL, EmbedDevice, EmbedDtype};
use ace_embed::{LoadRequest, load};
use std::path::PathBuf;
use std::time::Instant;

fn norm(v: &[f32]) -> f64 {
    v.iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt()
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| f64::from(x) * f64::from(y))
        .sum()
}

fn cache_dir() -> PathBuf {
    match std::env::var("ACE_MODEL_CACHE") {
        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::temp_dir().join("ace-test-models"),
    }
}

fn smoke(device: EmbedDevice, dtype: EmbedDtype) {
    let dir = cache_dir();
    let start = Instant::now();
    let mut embedder = load(&LoadRequest {
        model: DEFAULT_EMBED_MODEL,
        fake: false,
        allow_download: true,
        cache_dir: &dir,
        explicit_cache: true,
        repo_models: None,
        on_blocked: None,
        network: None,
        threads: None,
        device,
        dtype,
        on_download: Some(&|line| eprintln!("{line}")),
    })
    .unwrap_or_else(|error| panic!("{}", error.message()));
    let load_ms = start.elapsed().as_millis();
    let q = embedder
        .embed_query("parse a source file into symbols")
        .unwrap();
    let docs = embedder
        .embed_documents(&[
            "function parseFile(content, path) parse source into symbols".to_string(),
            "constant MAX_RETRIES network retry budget".to_string(),
        ])
        .unwrap();
    eprintln!(
        "real embed ({} {}): load {load_ms} ms, total {} ms",
        device.name(),
        dtype.name(),
        start.elapsed().as_millis()
    );
    assert_eq!(embedder.dimension(), 384);
    assert_eq!(embedder.dtype(), dtype);
    assert_eq!(q.len(), 384);
    assert!((norm(&q) - 1.0).abs() < 1e-3);
    assert!((norm(&docs[0]) - 1.0).abs() < 1e-3);
    assert!(
        dot(&q, &docs[0]) > dot(&q, &docs[1]),
        "relevant doc should score higher"
    );
    // One batch of two equals two batches of one (padding does not change the vectors).
    let singly: Vec<Vec<f32>> = [
        "function parseFile(content, path) parse source into symbols",
        "constant MAX_RETRIES network retry budget",
    ]
    .iter()
    .map(|t| {
        embedder
            .embed_documents(&[(*t).to_string()])
            .unwrap()
            .remove(0)
    })
    .collect();
    for (a, b) in docs.iter().zip(&singly) {
        // Dynamic int8 quantisation scales per tensor, so a padded batch differs slightly.
        let similarity = dot(a, b);
        eprintln!("batched vs single cosine {similarity:.6}");
        assert!(similarity > 0.98, "batched and single vectors diverge");
    }
}

#[test]
fn real_model_smoke() {
    if std::env::var_os("ACE_TEST_REAL_EMBED").is_none() {
        return;
    }
    smoke(EmbedDevice::Cpu, EmbedDtype::Q8);
}

#[cfg(windows)]
#[test]
fn real_model_directml() {
    if std::env::var_os("ACE_TEST_REAL_EMBED").is_none() {
        return;
    }
    ace_embed::dll_dirs::set_windows_dir(
        std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir")),
    );
    smoke(EmbedDevice::Dml, EmbedDtype::Q8);
}

/// A cancelled token terminates the ONNX Runtime run in progress (its own run options).
#[test]
fn real_model_call_terminates_on_cancel() {
    if std::env::var_os("ACE_TEST_REAL_EMBED").is_none() {
        return;
    }
    let dir = cache_dir();
    let mut embedder = load(&LoadRequest {
        model: DEFAULT_EMBED_MODEL,
        fake: false,
        allow_download: true,
        cache_dir: &dir,
        explicit_cache: true,
        repo_models: None,
        on_blocked: None,
        network: None,
        threads: Some(1),
        device: EmbedDevice::Cpu,
        dtype: EmbedDtype::Q8,
        on_download: Some(&|line| eprintln!("{line}")),
    })
    .unwrap_or_else(|error| panic!("{}", error.message()));
    // A call long enough (several seconds on one thread) to be cancelled in the middle.
    let texts: Vec<String> = (0..2000)
        .map(|i| {
            format!(
                "function handler{i}(request, response) {}",
                "token ".repeat(60)
            )
        })
        .collect();
    let token = ace_core::work::WorkToken::new();
    embedder.bind(Some(&token));
    let canceller = {
        let token = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            token.cancel();
            Instant::now()
        })
    };
    let result = embedder.embed_documents(&texts);
    let cancelled_at = canceller.join().unwrap();
    assert_eq!(result.err(), Some(ace_embed::EmbedError::Cancelled));
    eprintln!(
        "terminated {} ms after the cancel",
        cancelled_at.elapsed().as_millis()
    );
    assert!(cancelled_at.elapsed() < std::time::Duration::from_secs(2));
    // Unbound, the same session answers again.
    embedder.bind(None);
    assert_eq!(embedder.embed_documents(&texts[..2]).unwrap().len(), 2);
}
