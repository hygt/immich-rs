use std::fs;
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use image::imageops::FilterType;
use ort::session::Session;
use ort::value::{DynTensor, TensorElementType};
use serde::Deserialize;
use tokenizers::{EncodeOptions, PaddingParams, Tokenizer, TruncationParams};

use crate::download::{MlSettings, ensure_model, model_source};
use crate::image_ops::{
    RgbImageData, normalized_chw_f32, resize_exact, resize_shortest, rgb_to_chw_u8,
};
use crate::session::{InputSpec, create_session, extract_output_f32, session_inputs};

#[derive(Deserialize)]
#[serde(untagged)]
enum SizeValue {
    Single(u32),
    List(Vec<u32>),
}

#[derive(Deserialize)]
struct PreprocessConfig {
    size: SizeValue,
    mean: [f32; 3],
    std: [f32; 3],
    interpolation: Option<String>,
    resize_mode: Option<String>,
}

impl PreprocessConfig {
    fn size(&self) -> u32 {
        match &self.size {
            SizeValue::Single(size) => *size,
            SizeValue::List(list) => list.first().copied().unwrap_or(224),
        }
    }
}

pub struct VisualEncoder {
    model_name: String,
    session: Mutex<Session>,
    input: InputSpec,
    input_static: Option<Vec<usize>>,
    preprocess: PreprocessConfig,
    filter: FilterType,
}

impl VisualEncoder {
    pub fn load(settings: &MlSettings, model_name: &str) -> Result<Self> {
        let source = model_source(model_name)
            .ok_or_else(|| anyhow!("'{model_name}' is not a model OpenClipVisualEncoder runs"))?;
        if source != "openclip" && source != "mclip" {
            bail!("'{model_name}' is not a supported CLIP visual model");
        }
        let cache_dir = ensure_model(settings, "clip", model_name, &["visual"], true, "visual/model.onnx")?;
        let preprocess_path = cache_dir.join("visual").join("preprocess_cfg.json");
        let preprocess: PreprocessConfig = serde_json::from_slice(
            &fs::read(&preprocess_path)
                .with_context(|| format!("unable to read {}", preprocess_path.display()))?,
        )
        .context("unable to parse visual preprocess config")?;
        let model_path = cache_dir.join("visual").join("model.onnx");
        let session = create_session(&model_path, settings, 2, Some(&cache_dir))?;
        let inputs = session_inputs(&session);
        if inputs.is_empty() {
            bail!("visual model has no inputs");
        }
        let input = inputs[0].clone();
        let input_static = input_static_shape(&input);
        tracing::debug!(
            model = model_name,
            ?input,
            outputs = ?crate::session::session_output_names(&session),
            "loaded CLIP visual model"
        );
        let filter = crate::image_ops::filter_for_interpolation(
            preprocess.interpolation.as_deref().unwrap_or("bicubic"),
        );
        Ok(Self {
            model_name: model_name.to_string(),
            session: Mutex::new(session),
            input,
            input_static,
            preprocess,
            filter,
        })
    }

    pub fn encode(&self, image: &RgbImageData) -> Result<Vec<f32>> {
        let size = self.preprocess.size();
        let resized = match self
            .preprocess
            .resize_mode
            .as_deref()
            .unwrap_or("shortest")
        {
            "squash" => resize_exact(image, size, size, self.filter),
            "shortest" => resize_shortest(image, size, self.filter),
            mode => bail!("unsupported resize_mode {mode:?}"),
        };
        let normalized_input = self.input.dtype == TensorElementType::Uint8;
        let channels_first = normalized_input
            && self.input.shape.len() == 4
            && self.input.shape[1] == 3;
        let shape = if normalized_input {
            if channels_first {
                vec![1usize, 3, size as usize, size as usize]
            } else {
                vec![1usize, size as usize, size as usize, 3]
            }
        } else {
            vec![1usize, 3, size as usize, size as usize]
        };
        let shape = fit_shape(shape, self.input_static.as_deref(), self.input.shape.as_slice());
        let tensor = if normalized_input {
            let data = if channels_first {
                rgb_to_chw_u8(&resized)
            } else {
                resized.data.clone()
            };
            crate::session::tensor_from_u8(shape, data)?
        } else {
            let data = normalized_chw_f32(&resized, self.preprocess.mean, self.preprocess.std);
            crate::session::tensor_from_f32(shape, data)?
        };
        let mut session = self.session.lock().map_err(|_| anyhow!("visual session lock poisoned"))?;
        let output_name = {
            let names = crate::session::session_output_names(&session);
            names
                .first()
                .cloned()
                .ok_or_else(|| anyhow!("visual model has no outputs"))?
        };
        let outputs = session.run(ort::inputs![self.input.name.as_str() => tensor])?;
        let (_, data) = extract_output_f32(&outputs, &output_name)?;
        Ok(data)
    }

    pub fn model_name(&self) -> &str {
        &self.model_name
    }
}

fn input_static_shape(input: &InputSpec) -> Option<Vec<usize>> {
    if input.shape.is_empty() {
        return None;
    }
    let mut dims = Vec::with_capacity(input.shape.len());
    for dim in &input.shape {
        dims.push(if *dim > 0 { *dim as usize } else { 0 });
    }
    Some(dims)
}

fn fit_shape(mut shape: Vec<usize>, static_shape: Option<&[usize]>, symbolic: &[i64]) -> Vec<usize> {
    if let Some(static_shape) = static_shape {
        if static_shape.len() == shape.len() {
            for (index, dim) in static_shape.iter().enumerate() {
                if *dim > 0 {
                    shape[index] = *dim;
                }
            }
        }
    }
    let _ = symbolic;
    shape
}

#[derive(Default, Deserialize)]
struct TextConfig {
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    tokenizer_kwargs: Option<serde_json::Value>,
}

#[derive(Default, Deserialize)]
struct ClipConfig {
    #[serde(default)]
    text_cfg: TextConfig,
}

#[derive(Deserialize)]
struct TokenizerConfig {
    pad_token: Option<String>,
}

pub struct TextualEncoder {
    model_name: String,
    session: Mutex<Session>,
    input_specs: Vec<InputSpec>,
    output_name: String,
    tokenizer: Tokenizer,
    context_length: usize,
    pad_token: String,
    pad_id: u32,
    canonicalize: bool,
    is_nllb: bool,
    embedding_input: Option<EmbeddingTable>,
}

struct EmbeddingTable {
    _name: String,
    vocab: usize,
    dim: usize,
    f16: bool,
    data_path: std::path::PathBuf,
    offset: usize,
}

impl TextualEncoder {
    pub fn load(settings: &MlSettings, model_name: &str) -> Result<Self> {
        let source = model_source(model_name)
            .ok_or_else(|| anyhow!("'{model_name}' is not a CLIP textual model"))?;
        if source != "openclip" && source != "mclip" {
            bail!("'{model_name}' is not a supported CLIP textual model");
        }
        let cache_dir =
            ensure_model(settings, "clip", model_name, &["textual"], true, "textual/model.onnx")?;
        let config_path = cache_dir.join("config.json");
        let clip_config: ClipConfig = fs::read(&config_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let context_length = clip_config.text_cfg.context_length.unwrap_or(77);
        let canonicalize = clip_config
            .text_cfg
            .tokenizer_kwargs
            .as_ref()
            .and_then(|kwargs| kwargs.get("clean"))
            .and_then(|value| value.as_str())
            == Some("canonicalize");
        let tokenizer_config_path = cache_dir.join("textual").join("tokenizer_config.json");
        let tokenizer_config: TokenizerConfig = fs::read(&tokenizer_config_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(TokenizerConfig { pad_token: None });
        let tokenizer_path = cache_dir.join("textual").join("tokenizer.json");
        let tokenizer = tokenizers::from_file(&tokenizer_path)
            .map_err(|error| anyhow!("unable to load tokenizer {}: {error}", tokenizer_path.display()))?;
        let pad_token = tokenizer_config
            .pad_token
            .or_else(|| tokenizer.token_to_id("<|endoftext|>").map(|_| "<|endoftext|>".to_string()))
            .ok_or_else(|| anyhow!("tokenizer pad token not found"))?;
        let pad_id = tokenizer
            .token_to_id(&pad_token)
            .ok_or_else(|| anyhow!("Pad token '{pad_token}' not found in tokenizer vocab"))?;
        let model_path = cache_dir.join("textual").join("model.onnx");
        let session = create_session(&model_path, settings, 4, Some(&cache_dir))?;
        let input_specs = session_inputs(&session);
        let output_names = crate::session::session_output_names(&session);
        let output_name = output_names
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("textual model has no outputs"))?;
        let metadata_embedding = session
            .metadata()
            .ok()
            .and_then(|metadata| metadata.custom("embedding"));
        tracing::debug!(
            model = model_name,
            ?input_specs,
            ?output_names,
            ?metadata_embedding,
            "loaded CLIP textual model"
        );
        let embedding_input = if input_specs.iter().any(|spec| spec.name == "token_embeds") {
            let table_name = metadata_embedding.ok_or_else(|| {
                anyhow!("textual model expects token_embeds but has no embedding metadata")
            })?;
            Some(load_embedding_table(&cache_dir, &table_name, &input_specs)?)
        } else {
            None
        };
        Ok(Self {
            model_name: model_name.to_string(),
            session: Mutex::new(session),
            input_specs,
            output_name,
            tokenizer,
            context_length,
            pad_token,
            pad_id,
            canonicalize,
            is_nllb: model_name.starts_with("nllb"),
            embedding_input,
        })
    }

    pub fn encode(&self, text: &str, language: Option<&str>) -> Result<Vec<f32>> {
        let mut cleaned = clean_text(text, self.canonicalize);
        if self.is_nllb {
            let code = language
                .and_then(|language| nllb_language_code(language))
                .unwrap_or("eng_Latn");
            cleaned = format!("{code}{cleaned}");
        }
        let padding = PaddingParams::fixed(self.context_length)
            .with_pad_id(self.pad_id)
            .with_pad_token(self.pad_token.clone());
        let options = EncodeOptions::default()
            .with_padding(padding)
            .with_truncation(TruncationParams::new(self.context_length));
        let encodings = self
            .tokenizer
            .encode(cleaned, &options)
            .wait()
            .map_err(|error| anyhow!("tokenization failed: {error}"))?;
        let encoding = encodings
            .first()
            .ok_or_else(|| anyhow!("tokenizer returned no encodings"))?;
        let ids: Vec<i64> = encoding.ids().iter().map(|id| *id as i64).collect();
        let mask: Vec<i64> = encoding
            .attention_mask()
            .map(|mask| mask.iter().map(|value| *value as i64).collect())
            .unwrap_or_else(|| vec![1; ids.len()]);
        let mut inputs: Vec<(String, DynTensor)> = Vec::new();
        for spec in &self.input_specs {
            let tensor = match spec.name.as_str() {
                "text" | "input_ids" => match spec.dtype {
                    TensorElementType::Int64 => {
                        crate::session::tensor_from_i64(vec![1, ids.len()], ids.clone())?
                    }
                    TensorElementType::Int32 => crate::session::tensor_from_i32(
                        vec![1, ids.len()],
                        ids.iter().map(|id| *id as i32).collect(),
                    )?,
                    other => bail!("unsupported token input dtype: {other:?}"),
                },
                "attention_mask" => match spec.dtype {
                    TensorElementType::Int64 => {
                        crate::session::tensor_from_i64(vec![1, mask.len()], mask.clone())?
                    }
                    TensorElementType::Int32 => crate::session::tensor_from_i32(
                        vec![1, mask.len()],
                        mask.iter().map(|value| *value as i32).collect(),
                    )?,
                    other => bail!("unsupported attention mask dtype: {other:?}"),
                },
                "token_embeds" => {
                    let table = self
                        .embedding_input
                        .as_ref()
                        .ok_or_else(|| anyhow!("embedding input table missing"))?;
                    let data = table.gather(&ids)?;
                    crate::session::tensor_from_f32(vec![1, ids.len(), table.dim], data)?
                }
                other => bail!("unsupported textual model input '{other}'"),
            };
            inputs.push((spec.name.clone(), tensor));
        }
        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow!("textual session lock poisoned"))?;
        let input_entries: Vec<(std::borrow::Cow<'_, str>, ort::session::SessionInputValue<'_>)> =
            inputs
                .into_iter()
                .map(|(name, tensor)| {
                    (
                        std::borrow::Cow::Owned(name),
                        ort::session::SessionInputValue::from(tensor),
                    )
                })
                .collect();
        let outputs = session.run(input_entries)?;
        let (_, data) = extract_output_f32(&outputs, &self.output_name)?;
        Ok(data)
    }

    pub fn model_name(&self) -> &str {
        &self.model_name
    }
}

fn load_embedding_table(
    cache_dir: &Path,
    table_name: &str,
    input_specs: &[InputSpec],
) -> Result<EmbeddingTable> {
    let model_dir = cache_dir.join("textual");
    let safetensors = model_dir.join("model.safetensors");
    use std::io::Read;
    let mut reader = std::io::BufReader::new(fs::File::open(&safetensors)?);
    let mut len_buf = [0u8; 8];
    reader
        .read_exact(&mut len_buf)
        .map_err(|_| anyhow!("safetensors header missing"))?;
    let header_len = u64::from_le_bytes(len_buf) as usize;
    let mut header_bytes = vec![0u8; header_len];
    reader.read_exact(&mut header_bytes)?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)?;
    let object = header
        .as_object()
        .ok_or_else(|| anyhow!("invalid safetensors header"))?;
    let candidates = [table_name.to_string(), format!("{table_name}.weight")];
    let mut found = None;
    for (key, value) in object {
        if key == "__metadata__" {
            continue;
        }
        if candidates.iter().any(|candidate| candidate == key)
            || key.contains(table_name)
            || table_name.contains(key)
            || key.starts_with("token_embedding")
        {
            found = Some((key.clone(), value.clone()));
            if key == table_name {
                break;
            }
        }
    }
    let (key, info) = found.ok_or_else(|| anyhow!("embedding tensor '{table_name}' not found in safetensors"))?;
    let dtype = info
        .get("dtype")
        .and_then(|value| value.as_str())
        .unwrap_or("F16");
    let shape = info
        .get("shape")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_u64().map(|value| value as usize))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let offsets = info
        .get("data_offsets")
        .and_then(|value| value.as_array())
        .ok_or_else(|| anyhow!("safetensors data_offsets missing"))?;
    let start = offsets
        .first()
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as usize;
    let vocab = shape.first().copied().unwrap_or(0);
    let dim = shape.get(1).copied().unwrap_or(0);
    let expected_from_input = input_specs
        .iter()
        .find(|spec| spec.name == "token_embeds")
        .and_then(|spec| spec.shape.get(1))
        .copied()
        .filter(|value| *value > 0)
        .map(|value| value as usize);
    let dim = expected_from_input.unwrap_or(dim);
    if dtype != "F16" && dtype != "F32" {
        bail!("unsupported embedding dtype {dtype} for tensor {key}");
    }
    let f16 = dtype == "F16";
    Ok(EmbeddingTable {
        _name: key,
        vocab,
        dim,
        f16,
        data_path: safetensors,
        offset: start,
    })
}

impl EmbeddingTable {
    fn gather(&self, ids: &[i64]) -> Result<Vec<f32>> {
        use std::io::{Read, Seek, SeekFrom};
        let element_size = if self.f16 { 2 } else { 4 };
        let mut file = fs::File::open(&self.data_path)?;
        let mut out = Vec::with_capacity(ids.len() * self.dim);
        for id in ids {
            let row = (*id).max(0) as usize % self.vocab.max(1);
            let position = self.offset + row * self.dim * element_size;
            file.seek(SeekFrom::Start(position as u64))?;
            let mut bytes = vec![0u8; self.dim * element_size];
            file.read_exact(&mut bytes)?;
            if self.f16 {
                for chunk in bytes.chunks_exact(2) {
                    let value = half::f16::from_le_bytes([chunk[0], chunk[1]]);
                    out.push(value.to_f32());
                }
            } else {
                for chunk in bytes.chunks_exact(4) {
                    out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
                }
            }
        }
        Ok(out)
    }
}

fn clean_text(text: &str, canonicalize: bool) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if canonicalize {
        collapsed
            .chars()
            .filter(|character| !character.is_ascii_punctuation())
            .flat_map(|character| character.to_lowercase())
            .collect()
    } else {
        collapsed
    }
}

fn nllb_language_code(language: &str) -> Option<&'static str> {
    let base = language.split('-').next().unwrap_or(language);
    match base {
        "en" => Some("eng_Latn"),
        "de" => Some("deu_Latn"),
        "fr" => Some("fra_Latn"),
        "es" => Some("spa_Latn"),
        "it" => Some("ita_Latn"),
        "pt" => Some("por_Latn"),
        "nl" => Some("nld_Latn"),
        "pl" => Some("pol_Latn"),
        "ru" => Some("rus_Cyrl"),
        "uk" => Some("ukr_Cyrl"),
        "zh" => Some("zho_Hans"),
        "ja" => Some("jpn_Hira"),
        "ko" => Some("kor_Hang"),
        "ar" => Some("arb_Arab"),
        "tr" => Some("tur_Latn"),
        "sv" => Some("swe_Latn"),
        "da" => Some("dan_Latn"),
        "fi" => Some("fin_Latn"),
        "nb" => Some("nob_Latn"),
        "cs" => Some("ces_Latn"),
        "sk" => Some("slk_Latn"),
        "hu" => Some("hun_Latn"),
        "ro" => Some("ron_Latn"),
        "bg" => Some("bul_Cyrl"),
        "el" => Some("ell_Grek"),
        "he" => Some("heb_Hebr"),
        "hi" => Some("hin_Deva"),
        "th" => Some("tha_Thai"),
        "vi" => Some("vie_Latn"),
        "id" => Some("ind_Latn"),
        "ms" => Some("zsm_Latn"),
        "no" | "nb-No" => Some("nob_Latn"),
        _ => None,
    }
}
