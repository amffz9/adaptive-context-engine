//! ONNX Runtime backend (`runtime-ort`): the [`Runtime`] of `pipeline.rs` over the `ort` crate,
//! with execution-provider selection for `--device`.
//!
//! Devices: `cpu` is the CPU provider; `dml` (compiled in on Windows), `cuda` (feature
//! `ort-cuda`) and `coreml` (macOS only) require their provider; `gpu` tries the
//! compiled-in GPU providers and fails when none registers; `auto` tries them in order and falls
//! back to the CPU silently; `webgpu` is not available in this build.
//!
//! DirectML is registered only when `DirectML.dll` is next to the executable or in the system
//! directory ([`DllDirs`]): the `ace` binary delay-loads it, and a delay-loaded DLL missing at
//! first use ends the process instead of failing the call.

use crate::dll_dirs::DllDirs;
use crate::pipeline::{HfEncoder, Pipeline, Runtime};
use crate::{EmbedError, Embedder, LoadRequest};
use ace_core::embedding::{EmbedDevice, EmbedModel};
use ace_core::work::{Interrupt, WorkToken};
use ort::environment::Environment;
use ort::ep::ExecutionProviderDispatch;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{RunOptions, Session};
use ort::value::{Tensor, TensorElementType};
use std::path::Path;
use std::sync::Arc;

/// One loaded ONNX session.
pub struct OrtRuntime {
    session: Session,
    input_names: Vec<String>,
    output_name: String,
    /// The work the session is bound to: each run then gets its own terminable run options.
    token: Option<WorkToken>,
}

/// Ends one run: ONNX Runtime's terminate flag on that run's options only.
struct Terminate(Arc<RunOptions>);

impl Interrupt for Terminate {
    fn interrupt(&self) {
        let _ = self.0.terminate();
    }
}

impl std::fmt::Debug for OrtRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrtRuntime")
            .field("inputs", &self.input_names)
            .finish_non_exhaustive()
    }
}

/// The library the DirectML provider needs.
#[cfg(windows)]
const DIRECTML_DLL: &str = "DirectML.dll";

/// GPU providers compiled into this build whose libraries `dirs` holds, in preference order.
#[allow(
    unused_mut,
    unused_variables,
    clippy::vec_init_then_push,
    reason = "which providers are pushed depends on the enabled Cargo features and the target"
)]
fn gpu_providers(dirs: &DllDirs) -> Vec<ExecutionProviderDispatch> {
    let mut providers: Vec<ExecutionProviderDispatch> = Vec::new();
    #[cfg(feature = "ort-cuda")]
    providers.push(ort::ep::CUDA::default().build());
    #[cfg(windows)]
    if dirs.contains(DIRECTML_DLL) {
        providers.push(ort::ep::DirectML::default().build());
    }
    #[cfg(target_os = "macos")]
    providers.push(ort::ep::CoreML::default().build());
    providers
}

/// The providers one device selects: `(providers, gpu)`. `dirs` is where DirectML must be found.
#[allow(
    unused_variables,
    reason = "`dirs` is read only where DirectML is compiled in"
)]
fn providers_for(
    device: EmbedDevice,
    dirs: &DllDirs,
) -> Result<(Vec<ExecutionProviderDispatch>, bool), EmbedError> {
    let unavailable = |name: &str, how: &str| {
        Err(EmbedError::Runtime(format!(
            "the {name} device is not available in this build ({how})"
        )))
    };
    match device {
        EmbedDevice::Cpu => Ok((Vec::new(), false)),
        EmbedDevice::Auto => Ok((gpu_providers(dirs), false)),
        EmbedDevice::Gpu => {
            let providers = gpu_providers(dirs);
            if providers.is_empty() {
                return unavailable(
                    "gpu",
                    "no GPU execution provider was compiled in or its library found",
                );
            }
            Ok((
                providers
                    .into_iter()
                    .map(ExecutionProviderDispatch::error_on_failure)
                    .collect(),
                true,
            ))
        }
        EmbedDevice::Dml => {
            #[cfg(windows)]
            if !dirs.contains(DIRECTML_DLL) {
                return Err(EmbedError::Runtime(format!(
                    "the dml device is not available: {DIRECTML_DLL} was not found in {}",
                    dirs.describe()
                )));
            }
            #[cfg(windows)]
            return Ok((
                vec![ort::ep::DirectML::default().build().error_on_failure()],
                true,
            ));
            #[cfg(not(windows))]
            unavailable("dml", "DirectML needs Windows")
        }
        EmbedDevice::Cuda => {
            #[cfg(feature = "ort-cuda")]
            return Ok((
                vec![ort::ep::CUDA::default().build().error_on_failure()],
                true,
            ));
            #[cfg(not(feature = "ort-cuda"))]
            unavailable("cuda", "build with the embed-ort-cuda feature")
        }
        EmbedDevice::Coreml => {
            #[cfg(target_os = "macos")]
            return Ok((
                vec![ort::ep::CoreML::default().build().error_on_failure()],
                true,
            ));
            #[cfg(not(target_os = "macos"))]
            unavailable("coreml", "CoreML needs macOS")
        }
        EmbedDevice::Webgpu => unavailable("webgpu", "WebGPU is experimental and not built"),
    }
}

/// ONNX Runtime allows one environment per process; every session shares it.
fn environment() -> Result<Environment, EmbedError> {
    static ENVIRONMENT: std::sync::OnceLock<Result<Environment, EmbedError>> =
        std::sync::OnceLock::new();
    ENVIRONMENT
        .get_or_init(|| ort::init().build().map_err(message))
        .clone()
}

fn message(error: impl std::fmt::Display) -> EmbedError {
    EmbedError::Runtime(error.to_string())
}

impl OrtRuntime {
    /// Opens `model_path` on `device` (`threads` caps the intra-op thread pool). `auto` falls back
    /// to the CPU when a GPU provider cannot be set up.
    pub fn open(
        model_path: &Path,
        device: EmbedDevice,
        threads: Option<usize>,
    ) -> Result<OrtRuntime, EmbedError> {
        match OrtRuntime::open_once(model_path, device, threads) {
            Err(_) if device == EmbedDevice::Auto => {
                OrtRuntime::open_once(model_path, EmbedDevice::Cpu, threads)
            }
            other => other,
        }
    }

    fn open_once(
        model_path: &Path,
        device: EmbedDevice,
        threads: Option<usize>,
    ) -> Result<OrtRuntime, EmbedError> {
        let (providers, gpu) = providers_for(device, &DllDirs::current())?;
        let environment = environment()?;
        let mut builder = Session::builder(&environment)
            .map_err(message)?
            .with_optimization_level(GraphOptimizationLevel::All)
            .map_err(message)?;
        if let Some(threads) = threads {
            builder = builder.with_intra_threads(threads).map_err(message)?;
        }
        if gpu || !providers.is_empty() {
            // DirectML and friends need sequential execution without memory-pattern reuse.
            builder = builder
                .with_memory_pattern(false)
                .map_err(message)?
                .with_parallel_execution(false)
                .map_err(message)?;
        }
        if !providers.is_empty() {
            builder = builder
                .with_execution_providers(providers)
                .map_err(message)?;
        }
        let session = builder.commit_from_file(model_path).map_err(message)?;
        let input_names: Vec<String> = session
            .inputs()
            .iter()
            .map(|input| input.name().to_string())
            .collect();
        // The first of `last_hidden_state`, `logits`, `token_embeddings` that exists; the first
        // output when none of them exists.
        let outputs: Vec<String> = session
            .outputs()
            .iter()
            .map(|output| output.name().to_string())
            .collect();
        let output_name = ["last_hidden_state", "logits", "token_embeddings"]
            .iter()
            .find(|wanted| outputs.iter().any(|name| name == *wanted))
            .map(|name| (*name).to_string())
            .or_else(|| outputs.first().cloned())
            .ok_or_else(|| EmbedError::Runtime("the model declares no outputs".to_string()))?;
        Ok(OrtRuntime {
            session,
            input_names,
            output_name,
            token: None,
        })
    }
}

impl Runtime for OrtRuntime {
    fn wants_token_type_ids(&self) -> bool {
        self.input_names.iter().any(|name| name == "token_type_ids")
    }

    fn bind(&mut self, token: Option<&WorkToken>) {
        self.token = token.cloned();
    }

    fn run(
        &mut self,
        shape: [usize; 2],
        ids: &[i64],
        mask: &[i64],
        types: Option<&[i64]>,
    ) -> Result<(Vec<f32>, [usize; 3]), EmbedError> {
        let dims = [shape[0] as i64, shape[1] as i64];
        let tensor = |data: &[i64]| Tensor::from_array((dims, data.to_vec())).map_err(message);
        let mut inputs: Vec<(String, Tensor<i64>)> = Vec::new();
        for name in &self.input_names {
            match name.as_str() {
                "input_ids" => inputs.push((name.clone(), tensor(ids)?)),
                "attention_mask" => inputs.push((name.clone(), tensor(mask)?)),
                "token_type_ids" => {
                    let zeros;
                    let data = match types {
                        Some(types) => types,
                        None => {
                            zeros = vec![0i64; ids.len()];
                            &zeros
                        }
                    };
                    inputs.push((name.clone(), tensor(data)?));
                }
                other => {
                    return Err(EmbedError::Runtime(format!(
                        "the model needs an unsupported input \"{other}\""
                    )));
                }
            }
        }
        // A bound run registers its own options for its length, so a late cancel cannot reach
        // another run.
        let run_options = match &self.token {
            Some(_) => Some(Arc::new(RunOptions::new().map_err(message)?)),
            None => None,
        };
        let _registration = match (&self.token, &run_options) {
            (Some(token), Some(options)) => {
                Some(token.register(Arc::new(Terminate(Arc::clone(options)))))
            }
            _ => None,
        };
        let outputs = match &run_options {
            Some(options) => self.session.run_with_options(inputs, options.as_ref()),
            None => self.session.run(inputs),
        }
        .map_err(message)?;
        let output = &outputs[self.output_name.as_str()];
        let (out_shape, data): (Vec<i64>, Vec<f32>) = match output.dtype().tensor_type() {
            Some(TensorElementType::Float16) => {
                let (shape, data) = output.try_extract_tensor::<half::f16>().map_err(message)?;
                (
                    shape.to_vec(),
                    data.iter().map(|value| value.to_f32()).collect(),
                )
            }
            _ => {
                let (shape, data) = output.try_extract_tensor::<f32>().map_err(message)?;
                (shape.to_vec(), data.to_vec())
            }
        };
        match out_shape.as_slice() {
            [rows, len, width] if *rows >= 0 && *len >= 0 && *width >= 0 => {
                Ok((data, [*rows as usize, *len as usize, *width as usize]))
            }
            other => Err(EmbedError::Runtime(format!(
                "the model's output has shape {other:?}; expected [batch, tokens, hidden]"
            ))),
        }
    }
}

/// Builds the pipeline for a registry model from the files already in the cache.
pub fn load(
    model: &'static EmbedModel,
    request: &LoadRequest<'_>,
    model_path: &Path,
) -> Result<Box<dyn Embedder>, EmbedError> {
    let repo_dir = crate::files::model_file_path(request.cache_dir, model, "tokenizer.json");
    let config = crate::files::model_file_path(request.cache_dir, model, "tokenizer_config.json");
    let encoder = HfEncoder::from_files(&repo_dir, &config)?;
    let runtime = OrtRuntime::open(model_path, request.device, request.threads)?;
    Ok(Box::new(Pipeline::new(
        model,
        request.dtype,
        Box::new(encoder),
        Box::new(runtime),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Directories that hold no DirectML.dll: the exe directory is an empty one, the system one
    /// unknown.
    fn no_directml(test: &str) -> DllDirs {
        let empty =
            std::env::temp_dir().join(format!("ace-no-directml-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        DllDirs {
            exe_dir: Some(empty),
            system_dir: None,
        }
    }

    fn remove(dirs: &DllDirs) {
        for dir in dirs.dirs() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn auto_without_directml_selects_no_directml() {
        let dirs = no_directml("auto");
        let (providers, gpu) = providers_for(EmbedDevice::Auto, &dirs).unwrap();
        assert!(!gpu);
        let expected =
            usize::from(cfg!(feature = "ort-cuda")) + usize::from(cfg!(target_os = "macos"));
        assert_eq!(providers.len(), expected);
        remove(&dirs);
    }

    #[test]
    fn unavailable_devices_name_why() {
        let dirs = no_directml("unavailable");
        let message = |device| {
            providers_for(device, &dirs)
                .err()
                .map(|error| error.message())
        };
        assert_eq!(
            message(EmbedDevice::Webgpu).as_deref(),
            Some(
                "the webgpu device is not available in this build (WebGPU is experimental and not built)"
            )
        );
        #[cfg(not(feature = "ort-cuda"))]
        {
            assert_eq!(
                message(EmbedDevice::Cuda).as_deref(),
                Some(
                    "the cuda device is not available in this build (build with the embed-ort-cuda feature)"
                )
            );
            #[cfg(not(target_os = "macos"))]
            assert_eq!(
                message(EmbedDevice::Gpu).as_deref(),
                Some(
                    "the gpu device is not available in this build (no GPU execution provider was compiled in or its library found)"
                )
            );
        }
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            message(EmbedDevice::Coreml).as_deref(),
            Some("the coreml device is not available in this build (CoreML needs macOS)")
        );
        remove(&dirs);
    }

    #[test]
    fn a_file_that_is_not_a_tokenizer_names_tokenizer_json() {
        let dir = std::env::temp_dir().join(format!("ace-bad-tokenizer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tokenizer.json");
        std::fs::write(&file, b"x").unwrap();
        let error = HfEncoder::from_files(&file, &dir.join("none.json")).unwrap_err();
        assert!(error.message().starts_with("tokenizer.json: "), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn dml_without_directml_is_an_error() {
        let dirs = no_directml("dml");
        let error = providers_for(EmbedDevice::Dml, &dirs)
            .err()
            .unwrap()
            .message();
        assert!(
            error.starts_with("the dml device is not available: DirectML.dll was not found in \""),
            "{error}"
        );
        assert!(error.contains("ace-no-directml-"), "{error}");
        remove(&dirs);
    }

    #[cfg(windows)]
    #[test]
    fn directml_is_registered_when_found() {
        let found = std::env::temp_dir().join(format!("ace-directml-{}", std::process::id()));
        std::fs::create_dir_all(&found).unwrap();
        std::fs::write(found.join(DIRECTML_DLL), b"").unwrap();
        let dirs = DllDirs {
            exe_dir: None,
            system_dir: Some(found),
        };
        let (auto, _) = providers_for(EmbedDevice::Auto, &dirs).unwrap();
        assert_eq!(auto.len(), 1 + usize::from(cfg!(feature = "ort-cuda")));
        let (dml, gpu) = providers_for(EmbedDevice::Dml, &dirs).unwrap();
        assert_eq!(dml.len(), 1);
        assert!(gpu);
        remove(&dirs);
    }
}
