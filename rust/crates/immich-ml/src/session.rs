use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, bail};
use ort::environment::Environment;
use ort::ep::{CPU, ExecutionProvider, OpenVINO};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionOutputs};
use ort::value::{DynTensor, DynValue, Tensor, TensorElementType, ValueType};

use crate::download::MlSettings;

static ORT_ENV: OnceLock<Environment> = OnceLock::new();
static OPENVINO_STATE: OnceLock<bool> = OnceLock::new();

fn ort_env() -> &'static Environment {
    ORT_ENV.get_or_init(|| {
        ort::init()
            .with_name("immich-ml-rust")
            .with_telemetry(false)
            .build()
            .expect("failed to initialize ONNX Runtime environment")
    })
}

fn openvino_available() -> bool {
    if std::env::var("MACHINE_LEARNING_DISABLE_OPENVINO")
        .ok()
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
    {
        return false;
    }
    *OPENVINO_STATE.get_or_init(|| match OpenVINO::is_available() {
        Ok(available) => {
            if available {
                tracing::info!("ONNX Runtime OpenVINO execution provider is available");
            } else {
                tracing::info!(
                    "ONNX Runtime OpenVINO execution provider is unavailable; falling back to CPU"
                );
            }
            available
        }
        Err(error) => {
            tracing::warn!("unable to query OpenVINO execution provider availability: {error}");
            false
        }
    })
}

pub fn create_session(
    path: &Path,
    settings: &MlSettings,
    threads: usize,
    cache_dir: Option<&Path>,
) -> Result<Session> {
    if openvino_available() {
        match create_session_with_ep(path, settings, threads, cache_dir, true) {
            Ok(session) => return Ok(session),
            Err(error) => {
                tracing::warn!(
                    "failed to create OpenVINO session for {} ({error:#}); falling back to CPU",
                    path.display()
                );
            }
        }
    }
    create_session_with_ep(path, settings, threads, cache_dir, false)
}

fn create_session_with_ep(
    path: &Path,
    settings: &MlSettings,
    threads: usize,
    cache_dir: Option<&Path>,
    use_openvino: bool,
) -> Result<Session> {
    let mut builder = Session::builder(ort_env())?;
    builder = builder
        .with_optimization_level(GraphOptimizationLevel::All)
        .unwrap_or_else(|error| error.recover());
    builder = builder
        .with_intra_threads(threads.max(1))
        .unwrap_or_else(|error| error.recover());
    builder = builder
        .with_config_entry("session.set_denormal_as_zero", "1")
        .unwrap_or_else(|error| error.recover());
    if use_openvino {
        let mut openvino = OpenVINO::default().with_device_type(&settings.openvino_device);
        if let Some(dir) = cache_dir {
            let cache = dir.join("openvino-cache");
            let _ = std::fs::create_dir_all(&cache);
            openvino = openvino.with_cache_dir(cache.to_string_lossy());
        }
        let eps = [openvino.build(), CPU::default().build()];
        builder = builder
            .with_execution_providers(eps)
            .map_err(|error| anyhow!("unable to register execution providers: {error}"))?;
    } else {
        let eps = [CPU::default().build()];
        builder = builder
            .with_execution_providers(eps)
            .unwrap_or_else(|error| error.recover());
    }
    builder
        .commit_from_file(path)
        .with_context(|| format!("unable to load ONNX model {}", path.display()))
}

#[derive(Clone, Debug)]
pub struct InputSpec {
    pub name: String,
    pub dtype: TensorElementType,
    pub shape: Vec<i64>,
}

pub fn session_inputs(session: &Session) -> Vec<InputSpec> {
    session
        .inputs()
        .iter()
        .map(|input| {
            let (dtype, shape) = match input.dtype() {
                ValueType::Tensor {
                    ty,
                    shape,
                    dimension_symbols: _,
                } => (*ty, shape.to_vec()),
                _ => (TensorElementType::Float32, Vec::new()),
            };
            InputSpec {
                name: input.name().to_string(),
                dtype,
                shape,
            }
        })
        .collect()
}

pub fn session_output_names(session: &Session) -> Vec<String> {
    session
        .outputs()
        .iter()
        .map(|output| output.name().to_string())
        .collect()
}

pub fn extract_tensor_f32(value: &DynValue) -> Result<(Vec<i64>, Vec<f32>)> {
    let (shape, data) = match value.dtype() {
        ValueType::Tensor {
            ty: TensorElementType::Float32,
            ..
        } => {
            let (shape, data) = value
                .try_extract_tensor::<f32>()
                .map_err(|error| anyhow!("unable to extract f32 tensor: {error}"))?;
            (shape.to_vec(), data.to_vec())
        }
        ValueType::Tensor {
            ty: TensorElementType::Float16,
            ..
        } => {
            let (shape, data) = value
                .try_extract_tensor::<half::f16>()
                .map_err(|error| anyhow!("unable to extract f16 tensor: {error}"))?;
            (
                shape.to_vec(),
                data.iter().map(|value| value.to_f32()).collect(),
            )
        }
        ValueType::Tensor {
            ty: TensorElementType::Float64,
            ..
        } => {
            let (shape, data) = value
                .try_extract_tensor::<f64>()
                .map_err(|error| anyhow!("unable to extract f64 tensor: {error}"))?;
            (
                shape.to_vec(),
                data.iter().map(|value| *value as f32).collect(),
            )
        }
        other => bail!("unsupported model output type: {other:?}"),
    };
    Ok((shape, data))
}

pub fn extract_output_f32(outputs: &SessionOutputs<'_>, name: &str) -> Result<(Vec<i64>, Vec<f32>)> {
    let value = outputs
        .get(name)
        .ok_or_else(|| anyhow!("model output '{name}' missing"))?;
    extract_tensor_f32(value)
}

pub fn tensor_from_u8(shape: Vec<usize>, data: Vec<u8>) -> Result<DynTensor> {
    let tensor = Tensor::from_array((shape, data))
        .map_err(|error| anyhow!("unable to create uint8 tensor: {error}"))?;
    Ok(tensor.upcast())
}

pub fn tensor_from_f32(shape: Vec<usize>, data: Vec<f32>) -> Result<DynTensor> {
    let tensor = Tensor::from_array((shape, data))
        .map_err(|error| anyhow!("unable to create f32 tensor: {error}"))?;
    Ok(tensor.upcast())
}

pub fn tensor_from_i32(shape: Vec<usize>, data: Vec<i32>) -> Result<DynTensor> {
    let tensor = Tensor::from_array((shape, data))
        .map_err(|error| anyhow!("unable to create i32 tensor: {error}"))?;
    Ok(tensor.upcast())
}

pub fn tensor_from_i64(shape: Vec<usize>, data: Vec<i64>) -> Result<DynTensor> {
    let tensor = Tensor::from_array((shape, data))
        .map_err(|error| anyhow!("unable to create i64 tensor: {error}"))?;
    Ok(tensor.upcast())
}
