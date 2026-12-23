use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

#[derive(Clone, Debug)]
pub struct MlSettings {
    pub cache_folder: PathBuf,
    pub revision: String,
    pub organization: String,
    pub hf_endpoint: String,
    pub hf_token: Option<String>,
    pub openvino_device: String,
    pub threads: usize,
    pub legacy_models: bool,
    pub offline: bool,
    pub model_ttl_seconds: u64,
}

impl MlSettings {
    pub fn from_env() -> Self {
        let cache_folder = std::env::var("MACHINE_LEARNING_CACHE_FOLDER")
            .or_else(|_| std::env::var("IMMICH_MODEL_CACHE"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
                PathBuf::from(home).join(".cache").join("immich_ml")
            });
        let revision =
            std::env::var("MACHINE_LEARNING_MODEL_REVISION").unwrap_or_else(|_| "v2".to_string());
        let organization = std::env::var("MACHINE_LEARNING_MODEL_ORGANIZATION")
            .unwrap_or_else(|_| "immich-app".to_string());
        let hf_endpoint = std::env::var("HF_ENDPOINT")
            .unwrap_or_else(|_| "https://huggingface.co".to_string());
        let hf_endpoint = hf_endpoint.trim_end_matches('/').to_string();
        let hf_token = std::env::var("HF_TOKEN")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let device = std::env::var("MACHINE_LEARNING_OPENVINO_DEVICE")
            .ok()
            .or_else(|| {
                std::env::var("DEVICE").ok().and_then(|value| match value.to_ascii_lowercase().as_str() {
                    "gpu" | "igpu" => Some("GPU".to_string()),
                    "npu" => Some("NPU".to_string()),
                    _ => None,
                })
            })
            .unwrap_or_else(|| "CPU".to_string());
        let threads = std::env::var("MACHINE_LEARNING_REQUEST_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(4);
        let legacy_models = revision == "main";
        let offline = ["MACHINE_LEARNING_OFFLINE", "HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE"]
            .iter()
            .any(|key| {
                std::env::var(key)
                    .ok()
                    .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            });
        let model_ttl_seconds = std::env::var("MACHINE_LEARNING_MODEL_TTL")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(300);
        Self {
            cache_folder,
            revision,
            organization,
            hf_endpoint,
            hf_token,
            openvino_device: device,
            threads,
            legacy_models,
            offline,
            model_ttl_seconds,
        }
    }

    pub fn model_cache_dir(&self, task: &str, model_name: &str) -> PathBuf {
        let base = self
            .cache_folder
            .join(task)
            .join(clean_name(model_name));
        if self.legacy_models {
            base
        } else {
            base.join(&self.revision)
        }
    }
}

pub fn clean_name(model_name: &str) -> String {
    let name = model_name.rsplit('/').next().unwrap_or(model_name);
    name.chars()
        .filter(|character| *character != '.')
        .map(|character| match character {
            ':' | '\\' | '/' => '_',
            other => other,
        })
        .collect()
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
    size: Option<u64>,
}

static AGENT: OnceLock<ureq::Agent> = OnceLock::new();

fn http_agent() -> &'static ureq::Agent {
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(None)
            .timeout_connect(Some(Duration::from_secs(30)))
            .build()
            .new_agent()
    })
}

fn is_ignored(path: &str) -> bool {
    path.ends_with(".armnn")
        || path.ends_with(".rknn")
        || path.starts_with(".git")
        || path.contains("/fp16/")
        || path.contains("/rknpu/")
        || path.ends_with(".md")
        || path == ".gitattributes"
}

fn tree_files(settings: &MlSettings, repo: &str) -> Result<Vec<TreeEntry>> {
    if settings.offline {
        bail!("Offline mode: model listing disabled for {repo}");
    }
    let url = format!(
        "{}/api/models/{}/{}/tree/{}?recursive=true",
        settings.hf_endpoint, settings.organization, repo, settings.revision
    );
    let mut request = http_agent().get(&url).header("User-Agent", "immich-ml-rust");
    if let Some(token) = &settings.hf_token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut response = request
        .call()
        .with_context(|| format!("unable to list model files at {url}"))?;
    let body = response
        .body_mut()
        .read_to_vec()
        .context("unable to read model file listing")?;
    let entries: Vec<TreeEntry> = serde_json::from_slice(&body)
        .with_context(|| format!("unable to parse model file listing from {url}"))?;
    Ok(entries)
}

fn fallback_files(subdirs: &[&str], include_config: bool) -> Vec<String> {
    let mut paths = Vec::new();
    if include_config {
        paths.push("config.json".to_string());
    }
    for subdir in subdirs {
        paths.push(format!("{subdir}/model.onnx"));
        paths.push(format!("{subdir}/model.safetensors"));
        match *subdir {
            "visual" => paths.push("visual/preprocess_cfg.json".to_string()),
            "textual" => {
                for name in [
                    "tokenizer.json",
                    "tokenizer_config.json",
                    "vocab.json",
                    "merges.txt",
                    "special_tokens_map.json",
                ] {
                    paths.push(format!("textual/{name}"));
                }
            }
            _ => {}
        }
    }
    paths
}

fn marker_name(subdirs: &[&str], include_config: bool) -> String {
    format!(
        ".complete-{}-{}",
        subdirs.join("_"),
        if include_config { "config" } else { "plain" }
    )
}

pub fn ensure_model(
    settings: &MlSettings,
    task: &str,
    model_name: &str,
    subdirs: &[&str],
    include_config: bool,
    marker_file: &str,
) -> Result<PathBuf> {
    let cache_dir = settings.model_cache_dir(task, model_name);
    let marker = cache_dir.join(marker_name(subdirs, include_config));
    let model_path = cache_dir.join(marker_file);
    if marker.exists() && model_path.is_file() {
        return Ok(cache_dir);
    }
    if settings.offline {
        if model_path.is_file() {
            return Ok(cache_dir);
        }
        bail!(
            "Offline mode: model {model_name} is not present in cache directory {}",
            cache_dir.display()
        );
    }
    fs::create_dir_all(&cache_dir)
        .with_context(|| format!("unable to create model cache directory {}", cache_dir.display()))?;
    let repo = clean_name(model_name);
    let candidates: Vec<(String, Option<u64>)> = match tree_files(settings, &repo) {
        Ok(entries) => entries
            .into_iter()
            .filter(|entry| entry.entry_type == "file")
            .filter(|entry| !is_ignored(&entry.path))
            .filter(|entry| {
                let in_subdir = subdirs
                    .iter()
                    .any(|subdir| entry.path.starts_with(&format!("{subdir}/")));
                let is_config = include_config && entry.path == "config.json";
                in_subdir || is_config
            })
            .map(|entry| (entry.path, entry.size))
            .collect(),
        Err(error) => {
            tracing::warn!("falling back to static model file list for {repo}: {error:#}");
            fallback_files(subdirs, include_config)
                .into_iter()
                .map(|path| (path, None))
                .collect()
        }
    };
    if candidates.is_empty() {
        bail!("no model files found for {repo} at revision {}", settings.revision);
    }
    let mut downloaded_any = false;
    for (path, size) in &candidates {
        let target = cache_dir.join(path);
        if target.is_file() {
            if let Some(expected) = size {
                if fs::metadata(&target).map(|meta| meta.len()).ok() == Some(*expected) {
                    continue;
                }
            } else {
                continue;
            }
        }
        match download_file_to(settings, &repo, path, &target) {
            Ok(()) => {
                downloaded_any = true;
            }
            Err(error) => {
                if size.is_none() && error.to_string().contains("404") {
                    continue;
                }
                return Err(error).with_context(|| format!("unable to download model file {path}"));
            }
        }
    }
    if !model_path.is_file() {
        bail!("Model file not found: {}", model_path.display());
    }
    if downloaded_any {
        tracing::info!("Downloaded model '{repo}' files to {}", cache_dir.display());
    }
    let _ = fs::write(&marker, b"ok");
    Ok(cache_dir)
}

fn download_file_to(settings: &MlSettings, repo: &str, path: &str, target: &Path) -> Result<()> {
    if settings.offline {
        bail!("Offline mode: download disabled for {repo}/{path}");
    }
    let url = format!(
        "{}/{}/{}/resolve/{}/{}",
        settings.hf_endpoint, settings.organization, repo, settings.revision, path
    );
    let mut request = http_agent().get(&url).header("User-Agent", "immich-ml-rust");
    if let Some(token) = &settings.hf_token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let response = request
        .call()
        .with_context(|| format!("request failed for {url}"))?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = target.with_extension(format!(
        "{}.part-{}",
        target.extension().and_then(|value| value.to_str()).unwrap_or("tmp"),
        std::process::id()
    ));
    let result = (|| -> Result<()> {
        let mut reader = response.into_body().into_reader();
        let mut file = fs::File::create(&temp)?;
        io::copy(&mut reader, &mut file)?;
        file.sync_all().ok();
        Ok(())
    })();
    match result {
        Ok(()) => {
            fs::rename(&temp, target)?;
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error)
        }
    }
}

pub fn model_source(model_name: &str) -> Option<&'static str> {
    let name = clean_name(model_name);
    if INSIGHTFACE_MODELS.contains(&name.as_str()) {
        Some("insightface")
    } else if MCLIP_MODELS.contains(&name.as_str()) {
        Some("mclip")
    } else if OPENCLIP_MODELS.contains(&name.as_str()) {
        Some("openclip")
    } else {
        None
    }
}

static INSIGHTFACE_MODELS: &[&str] = &["antelopev2", "buffalo_s", "buffalo_m", "buffalo_l"];

static MCLIP_MODELS: &[&str] = &[
    "LABSE-Vit-L-14",
    "XLM-Roberta-Large-Vit-B-16Plus",
    "XLM-Roberta-Large-Vit-B-32",
    "XLM-Roberta-Large-Vit-L-14",
];

static OPENCLIP_MODELS: &[&str] = &[
    "RN101__openai",
    "RN101__yfcc15m",
    "RN50__cc12m",
    "RN50__openai",
    "RN50__yfcc15m",
    "RN50x16__openai",
    "RN50x4__openai",
    "RN50x64__openai",
    "ViT-B-16-SigLIP-256__webli",
    "ViT-B-16-SigLIP-384__webli",
    "ViT-B-16-SigLIP-512__webli",
    "ViT-B-16-SigLIP-i18n-256__webli",
    "ViT-B-16-SigLIP__webli",
    "ViT-B-16-plus-240__laion400m_e31",
    "ViT-B-16-plus-240__laion400m_e32",
    "ViT-B-16__laion400m_e31",
    "ViT-B-16__laion400m_e32",
    "ViT-B-16__openai",
    "ViT-B-32__laion2b-s34b-b79k",
    "ViT-B-32__laion2b_e16",
    "ViT-B-32__laion400m_e31",
    "ViT-B-32__laion400m_e32",
    "ViT-B-32__openai",
    "ViT-H-14-378-quickgelu__dfn5b",
    "ViT-H-14-quickgelu__dfn5b",
    "ViT-H-14__laion2b-s32b-b79k",
    "ViT-L-14-336__openai",
    "ViT-L-14-quickgelu__dfn2b",
    "ViT-L-14__laion2b-s32b-b82k",
    "ViT-L-14__laion400m_e31",
    "ViT-L-14__laion400m_e32",
    "ViT-L-14__openai",
    "ViT-L-16-SigLIP-256__webli",
    "ViT-L-16-SigLIP-384__webli",
    "ViT-SO400M-14-SigLIP-384__webli",
    "ViT-g-14__laion2b-s12b-b42k",
    "XLM-Roberta-Base-ViT-B-32__laion5b_s13b_b90k",
    "XLM-Roberta-Large-ViT-H-14__frozen_laion5b_s13b_b90k",
    "nllb-clip-base-siglip__mrl",
    "nllb-clip-base-siglip__v1",
    "nllb-clip-large-siglip__mrl",
    "nllb-clip-large-siglip__v1",
    "ViT-B-16-SigLIP2__webli",
    "ViT-B-32-SigLIP2-256__webli",
    "ViT-L-16-SigLIP2-256__webli",
    "ViT-L-16-SigLIP2-384__webli",
    "ViT-L-16-SigLIP2-512__webli",
    "ViT-SO400M-14-SigLIP2-378__webli",
    "ViT-SO400M-14-SigLIP2__webli",
    "ViT-SO400M-16-SigLIP2-256__webli",
    "ViT-SO400M-16-SigLIP2-384__webli",
    "ViT-SO400M-16-SigLIP2-512__webli",
    "ViT-SO400M-14-SigLIP2-378__webli",
    "ViT-gopt-16-SigLIP2-256__webli",
    "ViT-gopt-16-SigLIP2-384__webli",
];

pub fn parse_validation_error(message: impl Into<String>) -> anyhow::Error {
    anyhow!(message.into())
}
