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

/// Only this adapter depends on the build target and local libraries.
fn accelerator(device: EmbedDevice, _dirs: &DllDirs) -> Option<ExecutionProviderDispatch> {
    match device {
        #[cfg(feature = "ort-cuda")]
        EmbedDevice::Cuda => Some(ort::ep::CUDA::default().build()),
        #[cfg(windows)]
        EmbedDevice::Dml if _dirs.contains(DIRECTML_DLL) => {
            Some(ort::ep::DirectML::default().build())
        }
        #[cfg(target_os = "macos")]
        EmbedDevice::Coreml => Some(ort::ep::CoreML::default().build()),
        _ => None,
    }
}

/// Auto and GPU share the same preference even when a build offers several providers.
fn gpu_providers<T>(discover: impl FnMut(EmbedDevice) -> Option<T>) -> Vec<T> {
    [EmbedDevice::Cuda, EmbedDevice::Dml, EmbedDevice::Coreml]
        .into_iter()
        .filter_map(discover)
        .collect()
}

fn providers_for(
    device: EmbedDevice,
    dirs: &DllDirs,
) -> Result<(Vec<ExecutionProviderDispatch>, bool), EmbedError> {
    use EmbedDevice::*;
    let discover = |candidate| accelerator(candidate, dirs);
    let providers = match device {
        Cpu => return Ok((Vec::new(), false)),
        Auto => return Ok((gpu_providers(discover), false)),
        Gpu => gpu_providers(discover),
        _ => discover(device).into_iter().collect(),
    };
    if providers.is_empty() {
        let how = match device {
            Gpu => "no GPU execution provider was compiled in or its library found",
            #[cfg(windows)]
            Dml => {
                return Err(EmbedError::Runtime(format!(
                    "the dml device is not available: {DIRECTML_DLL} was not found in {}",
                    dirs.describe()
                )));
            }
            #[cfg(not(windows))]
            Dml => "DirectML needs Windows",
            Cuda => "build with the embed-ort-cuda feature",
            Coreml => "CoreML needs macOS",
            Webgpu => "WebGPU is experimental and not built",
            Auto | Cpu => unreachable!(),
        };
        return Err(EmbedError::Runtime(format!(
            "the {} device is not available in this build ({how})",
            device.name()
        )));
    }
    Ok((
        providers
            .into_iter()
            .map(ExecutionProviderDispatch::error_on_failure)
            .collect(),
        true,
    ))
}

fn open_with_fallback<T>(
    device: EmbedDevice,
    mut open: impl FnMut(EmbedDevice) -> Result<T, EmbedError>,
) -> Result<T, EmbedError> {
    match open(device) {
        Err(_) if device == EmbedDevice::Auto => open(EmbedDevice::Cpu),
        result => result,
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
        open_with_fallback(device, |candidate| {
            Self::open_once(model_path, candidate, threads)
        })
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

    /// Exercise mixed builds without loading drivers. An empty list leaves ORT on CPU.
    #[test]
    fn preference_skips_missing_accelerators() {
        use EmbedDevice::*;
        for expected in [
            vec![],
            vec![Cuda],
            vec![Coreml],
            vec![Dml],
            vec![Cuda, Dml],
            vec![Cuda, Coreml],
        ] {
            assert_eq!(
                gpu_providers(|candidate| expected.contains(&candidate).then_some(candidate)),
                expected
            );
        }
    }

    /// A failed session may retry on CPU only when the user delegated device choice.
    #[test]
    fn only_auto_retries_on_cpu() {
        let open = |device| match device {
            EmbedDevice::Cpu => Ok(device),
            _ => Err(EmbedError::Runtime("session failed".into())),
        };
        assert_eq!(
            open_with_fallback(EmbedDevice::Auto, open).unwrap(),
            EmbedDevice::Cpu
        );
        assert!(open_with_fallback(EmbedDevice::Gpu, open).is_err());
    }

    /// Check the actual ORT names for this build and diagnostics for unavailable devices.
    #[test]
    fn native_providers_and_unavailable_devices() {
        let dirs = no_directml("unavailable");
        let (auto, required) = providers_for(EmbedDevice::Auto, &dirs).unwrap();
        assert!(!required);
        let names: Vec<_> = auto.iter().map(ExecutionProviderDispatch::name).collect();
        let expected: &[&str] = &[
            #[cfg(feature = "ort-cuda")]
            "CUDAExecutionProvider",
            #[cfg(target_os = "macos")]
            "CoreMLExecutionProvider",
        ];
        assert_eq!(names, expected);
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

    /// Bad tokenizer data must identify the file users need to replace.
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

    /// A missing delay-loaded DLL can abort the process. Auto must skip it, while an
    /// explicit request must report the search path. A discovered DLL enables both.
    #[cfg(windows)]
    #[test]
    fn directml_requires_its_library() {
        let dirs = no_directml("dml");
        let auto = || {
            let (providers, required) = providers_for(EmbedDevice::Auto, &dirs).unwrap();
            assert!(!required);
            providers
                .iter()
                .map(ExecutionProviderDispatch::name)
                .collect::<Vec<_>>()
        };
        let before = auto();
        let error = providers_for(EmbedDevice::Dml, &dirs)
            .err()
            .unwrap()
            .message();
        assert!(
            error.contains("DirectML.dll was not found") && error.contains("ace-no-directml-"),
            "{error}"
        );
        std::fs::write(dirs.exe_dir.as_ref().unwrap().join(DIRECTML_DLL), b"").unwrap();
        let mut expected = before;
        expected.push("DmlExecutionProvider");
        assert_eq!(auto(), expected);
        let (dml, required) = providers_for(EmbedDevice::Dml, &dirs).unwrap();
        assert!(required);
        assert_eq!(dml[0].name(), "DmlExecutionProvider");
        remove(&dirs);
    }
}
