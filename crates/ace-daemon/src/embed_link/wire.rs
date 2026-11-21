//! The frames between a host and its embedding worker, on the worker's standard input and output.
//!
//! A frame is a 4-byte little-endian length, then that many bytes of UTF-8 JSON, at most
//! [`MAX_FRAME`] bytes. Every frame carries the protocol version. Vectors travel as the `u32` bit
//! patterns of their `f32` values, so they arrive bit for bit. Each request carries a call id
//! (unique on one connection), and every frame back names the call it belongs to, so the calls of
//! several jobs share the one pair of pipes.

use ace_core::embedding::{EMBED_DEVICES, EmbedDtype, parse_embed_dtype};
use ace_embed::resolve::Blocked;
use ace_embed::{EmbedError, EmbedderMetrics, LoadRequest, Network};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;

/// The protocol version every frame carries.
pub const PROTOCOL: u32 = 1;
/// The largest frame body.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// A call's id on one connection.
pub type CallId = u64;
/// A worker's lease on one of its sessions, valid on that connection only.
pub type LeaseId = u64;

/// What a host asks of its worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToWorker {
    /// Load the session for `spec` (or find it loaded) and lease it: `loaded` or `failed`, after
    /// any `blocked` and `stderr` frames.
    Load { call: CallId, spec: LoadSpec },
    /// One model call on a leased session: `vectors` or `failed`.
    EmbedQuery {
        call: CallId,
        lease: LeaseId,
        text: String,
    },
    EmbedDocuments {
        call: CallId,
        lease: LeaseId,
        texts: Vec<String>,
    },
    /// The lease is no longer needed. No answer.
    Release { lease: LeaseId },
    /// Drop the idle sessions whose model files are under `directory`: `done`.
    Forget { call: CallId, directory: PathBuf },
    /// End the model call `call`, if it is still running. No answer of its own: the call fails
    /// with `cancelled`.
    Terminate { call: CallId },
}

/// What a worker sends back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FromWorker {
    /// The first frame: the worker is up.
    Ready {
        pid: u32,
    },
    /// A line for the calling job's stderr (a download).
    Stderr {
        call: CallId,
        text: String,
    },
    /// An operation the environment refused while the model was looked for.
    Blocked {
        call: CallId,
        operation: String,
        path: PathBuf,
        error: String,
    },
    Loaded {
        call: CallId,
        lease: LeaseId,
        session: SessionInfo,
    },
    Vectors {
        call: CallId,
        /// Each vector's `f32::to_bits`.
        vectors: Vec<Vec<u32>>,
        metrics: MetricsSpec,
    },
    Done {
        call: CallId,
    },
    Failed {
        call: CallId,
        error: ErrorSpec,
    },
}

impl FromWorker {
    /// The call the frame answers (`None` for `ready`).
    pub fn call(&self) -> Option<CallId> {
        match self {
            FromWorker::Ready { .. } => None,
            FromWorker::Stderr { call, .. }
            | FromWorker::Blocked { call, .. }
            | FromWorker::Loaded { call, .. }
            | FromWorker::Vectors { call, .. }
            | FromWorker::Done { call }
            | FromWorker::Failed { call, .. } => Some(*call),
        }
    }
}

/// A frame: the version and one message.
#[derive(Debug, Serialize, Deserialize)]
struct Frame<T> {
    v: u32,
    msg: T,
}

/// Why a frame could not be read.
#[derive(Debug)]
pub enum FrameError {
    Io(std::io::Error),
    /// Too long, not JSON of the expected shape, or another protocol version.
    Malformed(String),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Io(error) => write!(f, "{error}"),
            FrameError::Malformed(detail) => write!(f, "malformed frame: {detail}"),
        }
    }
}

/// Writes one frame and flushes.
pub fn write_frame<T: Serialize>(out: &mut dyn Write, msg: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(&Frame { v: PROTOCOL, msg })
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if body.len() > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("a frame of {} bytes is over the limit", body.len()),
        ));
    }
    let length = u32::try_from(body.len())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let mut bytes = Vec::with_capacity(body.len() + 4);
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(&body);
    out.write_all(&bytes)?;
    out.flush()
}

/// Reads one frame: `None` at the end of input between frames. A length over [`MAX_FRAME`] is
/// refused without reading the body.
pub fn read_frame<T: DeserializeOwned>(input: &mut dyn Read) -> Result<Option<T>, FrameError> {
    let mut length = [0u8; 4];
    let mut filled = 0;
    while filled < length.len() {
        match input.read(&mut length[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => {
                return Err(FrameError::Io(std::io::ErrorKind::UnexpectedEof.into()));
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(FrameError::Io(error)),
        }
    }
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_FRAME {
        return Err(FrameError::Malformed(format!(
            "a frame of {length} bytes is over the limit"
        )));
    }
    let mut body = vec![0u8; length];
    input.read_exact(&mut body).map_err(FrameError::Io)?;
    let frame: Frame<T> =
        serde_json::from_slice(&body).map_err(|error| FrameError::Malformed(error.to_string()))?;
    if frame.v != PROTOCOL {
        return Err(FrameError::Malformed(format!(
            "protocol {} (this build speaks {PROTOCOL})",
            frame.v
        )));
    }
    Ok(Some(frame.msg))
}

/// [`Network`] on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSpec {
    pub endpoint: Option<String>,
    pub proxy: Option<String>,
    pub no_proxy: Option<String>,
}

/// A [`LoadRequest`] without its callbacks, which become `blocked` and `stderr` frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadSpec {
    pub model: String,
    pub fake: bool,
    pub allow_download: bool,
    pub cache_dir: PathBuf,
    pub explicit_cache: bool,
    pub repo_models: Option<PathBuf>,
    pub network: Option<NetworkSpec>,
    pub threads: Option<usize>,
    pub device: String,
    pub dtype: String,
}

impl LoadSpec {
    pub fn of(request: &LoadRequest<'_>) -> LoadSpec {
        LoadSpec {
            model: request.model.to_string(),
            fake: request.fake,
            allow_download: request.allow_download,
            cache_dir: request.cache_dir.to_path_buf(),
            explicit_cache: request.explicit_cache,
            repo_models: request.repo_models.map(PathBuf::from),
            network: request.network.map(|network| NetworkSpec {
                endpoint: network.endpoint.clone(),
                proxy: network.proxy.clone(),
                no_proxy: network.no_proxy.clone(),
            }),
            threads: request.threads,
            device: request.device.name().to_string(),
            dtype: request.dtype.name().to_string(),
        }
    }

    /// The network settings, which [`LoadSpec::request`] borrows.
    pub fn network(&self) -> Option<Network> {
        self.network.as_ref().map(|network| Network {
            endpoint: network.endpoint.clone(),
            proxy: network.proxy.clone(),
            no_proxy: network.no_proxy.clone(),
        })
    }

    /// The request this spec was made of, with `network` (from [`LoadSpec::network`]) and the
    /// given callbacks.
    pub fn request<'a>(
        &'a self,
        network: Option<&'a Network>,
        on_blocked: Option<&'a dyn Fn(&Blocked)>,
        on_download: Option<&'a dyn Fn(&str)>,
    ) -> LoadRequest<'a> {
        LoadRequest {
            model: &self.model,
            fake: self.fake,
            allow_download: self.allow_download,
            cache_dir: &self.cache_dir,
            explicit_cache: self.explicit_cache,
            repo_models: self.repo_models.as_deref(),
            on_blocked,
            network,
            threads: self.threads,
            device: EMBED_DEVICES
                .into_iter()
                .find(|device| device.name() == self.device)
                .unwrap_or_default(),
            dtype: parse_embed_dtype(&self.dtype).unwrap_or_default(),
            on_download,
        }
    }
}

/// What a host needs to know of a leased session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub model: String,
    pub dimension: usize,
    pub max_chars: usize,
    pub dtype: String,
    /// The session runs (or may run) on a GPU.
    pub gpu: bool,
    /// The session was loaded for this request.
    pub fresh: bool,
    /// The session's work so far.
    pub metrics: MetricsSpec,
}

impl SessionInfo {
    pub fn dtype(&self) -> EmbedDtype {
        parse_embed_dtype(&self.dtype).unwrap_or_default()
    }
}

/// [`EmbedderMetrics`] on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MetricsSpec {
    pub inference_ms: f64,
    pub post_process_ms: f64,
}

impl From<EmbedderMetrics> for MetricsSpec {
    fn from(metrics: EmbedderMetrics) -> Self {
        MetricsSpec {
            inference_ms: metrics.inference_ms,
            post_process_ms: metrics.post_process_ms,
        }
    }
}

impl From<MetricsSpec> for EmbedderMetrics {
    fn from(metrics: MetricsSpec) -> Self {
        EmbedderMetrics {
            inference_ms: metrics.inference_ms,
            post_process_ms: metrics.post_process_ms,
        }
    }
}

/// [`EmbedError`] on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum ErrorSpec {
    Unavailable {
        model: String,
        allow_download: bool,
        detail: String,
    },
    UnknownModel {
        name: String,
    },
    Runtime {
        message: String,
    },
    Cancelled,
}

impl From<&EmbedError> for ErrorSpec {
    fn from(error: &EmbedError) -> Self {
        match error {
            EmbedError::Unavailable {
                model,
                allow_download,
                detail,
            } => ErrorSpec::Unavailable {
                model: model.clone(),
                allow_download: *allow_download,
                detail: detail.clone(),
            },
            EmbedError::UnknownModel(name) => ErrorSpec::UnknownModel { name: name.clone() },
            EmbedError::Runtime(message) => ErrorSpec::Runtime {
                message: message.clone(),
            },
            EmbedError::Cancelled => ErrorSpec::Cancelled,
        }
    }
}

impl From<ErrorSpec> for EmbedError {
    fn from(error: ErrorSpec) -> Self {
        match error {
            ErrorSpec::Unavailable {
                model,
                allow_download,
                detail,
            } => EmbedError::Unavailable {
                model,
                allow_download,
                detail,
            },
            ErrorSpec::UnknownModel { name } => EmbedError::UnknownModel(name),
            ErrorSpec::Runtime { message } => EmbedError::Runtime(message),
            ErrorSpec::Cancelled => EmbedError::Cancelled,
        }
    }
}

/// A refused operation as a `blocked` frame of `call`.
pub fn blocked_frame(call: CallId, blocked: &Blocked) -> FromWorker {
    FromWorker::Blocked {
        call,
        operation: blocked.operation.to_string(),
        path: blocked.path.clone(),
        error: blocked.error.clone(),
    }
}

/// A `blocked` frame's operation as the [`Blocked`] it was made of.
pub fn blocked_of(operation: &str, path: PathBuf, error: String) -> Blocked {
    Blocked {
        operation: ace_embed::resolve::operation_named(operation),
        path,
        error,
    }
}

/// Vectors as bit patterns.
pub fn vector_bits(vectors: &[Vec<f32>]) -> Vec<Vec<u32>> {
    vectors
        .iter()
        .map(|vector| vector.iter().map(|value| value.to_bits()).collect())
        .collect()
}

/// Bit patterns as vectors.
pub fn vectors_of(bits: Vec<Vec<u32>>) -> Vec<Vec<f32>> {
    bits.into_iter()
        .map(|vector| vector.into_iter().map(f32::from_bits).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_vectors_keep_every_bit() {
        let vectors = vec![vec![1.0f32, -0.0, f32::MIN_POSITIVE, 0.1 + 0.2, f32::NAN]];
        let sent = FromWorker::Vectors {
            call: 7,
            vectors: vector_bits(&vectors),
            metrics: MetricsSpec {
                inference_ms: 0.1 + 0.2,
                post_process_ms: 1e-300,
            },
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &sent).unwrap();
        let mut input: &[u8] = &bytes;
        let received: FromWorker = read_frame(&mut input).unwrap().unwrap();
        assert_eq!(received.call(), Some(7));
        let FromWorker::Vectors { vectors: bits, .. } = &received else {
            panic!("{received:?}")
        };
        let back = vectors_of(bits.clone());
        for (a, b) in back[0].iter().zip(&vectors[0]) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        assert_eq!(serde_json::to_string(&received).unwrap(), {
            serde_json::to_string(&sent).unwrap()
        });
        // The end of input between frames is not an error.
        assert!(read_frame::<FromWorker>(&mut input).unwrap().is_none());
    }

    #[test]
    fn an_oversized_or_cut_frame_is_refused() {
        let mut oversized: &[u8] = &(17u32 * 1024 * 1024).to_le_bytes();
        assert!(matches!(
            read_frame::<FromWorker>(&mut oversized),
            Err(FrameError::Malformed(_))
        ));
        let mut cut: &[u8] = &[3, 0, 0];
        assert!(matches!(
            read_frame::<FromWorker>(&mut cut),
            Err(FrameError::Io(_))
        ));
        let mut other_version = Vec::new();
        let body = br#"{"v":99,"msg":{"kind":"ready","pid":1}}"#;
        other_version.extend_from_slice(&(body.len() as u32).to_le_bytes());
        other_version.extend_from_slice(body);
        assert!(matches!(
            read_frame::<FromWorker>(&mut other_version.as_slice()),
            Err(FrameError::Malformed(_))
        ));
    }

    #[test]
    fn a_load_spec_is_the_request_it_was_made_of() {
        let network = Network {
            endpoint: Some("https://mirror.example".into()),
            proxy: Some("http://proxy.example:3128".into()),
            no_proxy: None,
        };
        let request = LoadRequest {
            model: "BAAI/bge-small-en-v1.5",
            fake: false,
            allow_download: true,
            cache_dir: std::path::Path::new("/c"),
            explicit_cache: true,
            repo_models: Some(std::path::Path::new("/r/.ace/models")),
            on_blocked: None,
            network: Some(&network),
            threads: Some(3),
            device: ace_core::embedding::EmbedDevice::Dml,
            dtype: EmbedDtype::Fp16,
            on_download: None,
        };
        let spec = LoadSpec::of(&request);
        let mut bytes = Vec::new();
        write_frame(
            &mut bytes,
            &ToWorker::Load {
                call: 1,
                spec: spec.clone(),
            },
        )
        .unwrap();
        let Some(ToWorker::Load { spec: back, .. }) = read_frame(&mut bytes.as_slice()).unwrap()
        else {
            panic!("not a load")
        };
        assert_eq!(back, spec);
        let network_back = back.network();
        let rebuilt = back.request(network_back.as_ref(), None, None);
        assert_eq!(format!("{rebuilt:?}"), format!("{request:?}"));
        assert_eq!(rebuilt.network, Some(&network));
        assert_eq!(rebuilt.repo_models, request.repo_models);
        assert!(rebuilt.explicit_cache);
        for error in [
            EmbedError::Unavailable {
                model: "m".into(),
                allow_download: true,
                detail: "d".into(),
            },
            EmbedError::UnknownModel("x".into()),
            EmbedError::Runtime("r".into()),
            EmbedError::Cancelled,
        ] {
            assert_eq!(EmbedError::from(ErrorSpec::from(&error)), error);
        }
    }
}
