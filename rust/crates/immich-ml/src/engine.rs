use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::download::{MlSettings, model_source};
use crate::image_ops::{RgbImageData, decode_image};
use crate::models::clip::{TextualEncoder, VisualEncoder};
use crate::models::face::{
    DetectedFace, FaceDetection, FaceDetector, FaceRecognizer, detect_and_recognize,
    serialize_embedding,
};

pub struct MlEngine {
    settings: MlSettings,
    cache: Mutex<ModelCache>,
    load_lock: Mutex<()>,
}

#[derive(Default)]
struct ModelCache {
    visual: HashMap<String, Arc<VisualEncoder>>,
    textual: HashMap<String, Arc<TextualEncoder>>,
    detector: HashMap<String, Arc<FaceDetector>>,
    recognizer: HashMap<String, Arc<FaceRecognizer>>,
    visual_used: HashMap<String, Instant>,
    textual_used: HashMap<String, Instant>,
    detector_used: HashMap<String, Instant>,
    recognizer_used: HashMap<String, Instant>,
}

fn prune_models<T>(
    models: &mut HashMap<String, Arc<T>>,
    used: &mut HashMap<String, Instant>,
    ttl: Duration,
    now: Instant,
) {
    let expired: Vec<String> = models
        .keys()
        .filter(|key| {
            used.get(*key)
                .is_none_or(|last_used| now.duration_since(*last_used) >= ttl)
        })
        .cloned()
        .collect();
    for key in expired {
        models.remove(&key);
        used.remove(&key);
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisualOptions {}

impl Default for VisualOptions {
    fn default() -> Self {
        Self {}
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextualOptions {
    pub language: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaceDetectionOptions {
    #[serde(rename = "minScore", default = "default_min_score")]
    pub min_score: f32,
}

impl Default for FaceDetectionOptions {
    fn default() -> Self {
        Self { min_score: 0.7 }
    }
}

fn default_min_score() -> f32 {
    0.7
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaceRecognitionOptions {}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot<O> {
    #[serde(rename = "modelName")]
    pub model_name: String,
    #[serde(default)]
    pub options: O,
}

impl<O: Default> Default for Slot<O> {
    fn default() -> Self {
        Self {
            model_name: String::new(),
            options: O::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipRequest {
    #[serde(default)]
    pub visual: Option<Slot<VisualOptions>>,
    #[serde(default)]
    pub textual: Option<Slot<TextualOptions>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FacialRecognitionRequest {
    #[serde(default)]
    pub detection: Option<Slot<FaceDetectionOptions>>,
    #[serde(default)]
    pub recognition: Option<Slot<FaceRecognitionOptions>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OcrRequest {
    #[serde(default)]
    pub detection: Option<Slot<Value>>,
    #[serde(default)]
    pub recognition: Option<Slot<Value>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineRequest {
    #[serde(default)]
    pub clip: ClipRequest,
    #[serde(default, rename = "facial-recognition")]
    pub facial_recognition: FacialRecognitionRequest,
    #[serde(default)]
    pub ocr: OcrRequest,
}

pub enum ModelInput {
    Image(RgbImageData),
    Text(String),
}

pub struct FaceResult {
    pub image_width: u32,
    pub image_height: u32,
    pub faces: Vec<DetectedFace>,
}

impl FaceResult {
    pub fn to_http_json(&self) -> Value {
        let faces = self
            .faces
            .iter()
            .map(|face| {
                json!({
                    "boundingBox": {
                        "x1": face.x1,
                        "y1": face.y1,
                        "x2": face.x2,
                        "y2": face.y2,
                    },
                    "embedding": serialize_embedding(&face.embedding),
                    "score": face.score,
                })
            })
            .collect::<Vec<_>>();
        json!(faces)
    }
}

impl MlEngine {
    pub fn new(settings: MlSettings) -> Arc<Self> {
        let engine = Arc::new(Self {
            settings,
            cache: Mutex::new(ModelCache::default()),
            load_lock: Mutex::new(()),
        });
        if engine.settings.model_ttl_seconds > 0 {
            let weak: Weak<Self> = Arc::downgrade(&engine);
            let interval = Duration::from_secs((engine.settings.model_ttl_seconds / 2).max(1));
            let _ = std::thread::Builder::new()
                .name("immich-ml-model-ttl".to_string())
                .spawn(move || {
                    loop {
                        std::thread::sleep(interval);
                        let Some(engine) = weak.upgrade() else {
                            break;
                        };
                        engine.prune_expired();
                    }
                });
        }
        engine
    }

    fn prune_expired(&self) {
        if self.settings.model_ttl_seconds == 0 {
            return;
        }
        let Ok(mut cache) = self.cache.lock() else {
            return;
        };
        let now = Instant::now();
        let ttl = Duration::from_secs(self.settings.model_ttl_seconds);
        let cache = &mut *cache;
        prune_models(&mut cache.visual, &mut cache.visual_used, ttl, now);
        prune_models(&mut cache.textual, &mut cache.textual_used, ttl, now);
        prune_models(&mut cache.detector, &mut cache.detector_used, ttl, now);
        prune_models(&mut cache.recognizer, &mut cache.recognizer_used, ttl, now);
    }

    pub fn cache_stats(&self) -> Value {
        self.prune_expired();
        let Ok(cache) = self.cache.lock() else {
            return json!({});
        };
        json!({
            "ttlSeconds": self.settings.model_ttl_seconds,
            "offline": self.settings.offline,
            "visual": cache.visual.keys().cloned().collect::<Vec<_>>(),
            "textual": cache.textual.keys().cloned().collect::<Vec<_>>(),
            "detection": cache.detector.keys().cloned().collect::<Vec<_>>(),
            "recognition": cache.recognizer.keys().cloned().collect::<Vec<_>>(),
        })
    }

    pub fn from_env() -> Arc<Self> {
        Self::new(MlSettings::from_env())
    }

    pub fn settings(&self) -> &MlSettings {
        &self.settings
    }

    pub fn visual(&self, model_name: &str) -> Result<Arc<VisualEncoder>> {
        self.prune_expired();
        let key = model_name.to_string();
        {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| anyhow!("model cache lock poisoned"))?;
            if let Some(model) = cache.visual.get(&key).cloned() {
                cache.visual_used.insert(key, Instant::now());
                return Ok(model);
            }
        }
        let _guard = self
            .load_lock
            .lock()
            .map_err(|_| anyhow!("model load lock poisoned"))?;
        if let Some(model) = self
            .cache
            .lock()
            .map_err(|_| anyhow!("model cache lock poisoned"))?
            .visual
            .get(&key)
            .cloned()
        {
            return Ok(model);
        }
        let model = Arc::new(VisualEncoder::load(&self.settings, model_name)?);
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow!("model cache lock poisoned"))?;
        cache.visual.insert(key.clone(), model.clone());
        cache.visual_used.insert(key, Instant::now());
        Ok(model)
    }

    pub fn textual(&self, model_name: &str) -> Result<Arc<TextualEncoder>> {
        self.prune_expired();
        let key = model_name.to_string();
        {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| anyhow!("model cache lock poisoned"))?;
            if let Some(model) = cache.textual.get(&key).cloned() {
                cache.textual_used.insert(key, Instant::now());
                return Ok(model);
            }
        }
        let _guard = self
            .load_lock
            .lock()
            .map_err(|_| anyhow!("model load lock poisoned"))?;
        if let Some(model) = self
            .cache
            .lock()
            .map_err(|_| anyhow!("model cache lock poisoned"))?
            .textual
            .get(&key)
            .cloned()
        {
            return Ok(model);
        }
        let model = Arc::new(TextualEncoder::load(&self.settings, model_name)?);
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow!("model cache lock poisoned"))?;
        cache.textual.insert(key.clone(), model.clone());
        cache.textual_used.insert(key, Instant::now());
        Ok(model)
    }

    pub fn detector(&self, model_name: &str) -> Result<Arc<FaceDetector>> {
        self.prune_expired();
        let key = model_name.to_string();
        {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| anyhow!("model cache lock poisoned"))?;
            if let Some(model) = cache.detector.get(&key).cloned() {
                cache.detector_used.insert(key, Instant::now());
                return Ok(model);
            }
        }
        let _guard = self
            .load_lock
            .lock()
            .map_err(|_| anyhow!("model load lock poisoned"))?;
        if let Some(model) = self
            .cache
            .lock()
            .map_err(|_| anyhow!("model cache lock poisoned"))?
            .detector
            .get(&key)
            .cloned()
        {
            return Ok(model);
        }
        let model = Arc::new(FaceDetector::load(&self.settings, model_name)?);
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow!("model cache lock poisoned"))?;
        cache.detector.insert(key.clone(), model.clone());
        cache.detector_used.insert(key, Instant::now());
        Ok(model)
    }

    pub fn recognizer(&self, model_name: &str) -> Result<Arc<FaceRecognizer>> {
        self.prune_expired();
        let key = model_name.to_string();
        {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| anyhow!("model cache lock poisoned"))?;
            if let Some(model) = cache.recognizer.get(&key).cloned() {
                cache.recognizer_used.insert(key, Instant::now());
                return Ok(model);
            }
        }
        let _guard = self
            .load_lock
            .lock()
            .map_err(|_| anyhow!("model load lock poisoned"))?;
        if let Some(model) = self
            .cache
            .lock()
            .map_err(|_| anyhow!("model cache lock poisoned"))?
            .recognizer
            .get(&key)
            .cloned()
        {
            return Ok(model);
        }
        let model = Arc::new(FaceRecognizer::load(&self.settings, model_name)?);
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow!("model cache lock poisoned"))?;
        cache.recognizer.insert(key.clone(), model.clone());
        cache.recognizer_used.insert(key, Instant::now());
        Ok(model)
    }

    pub fn encode_image(&self, model_name: &str, image_bytes: &[u8]) -> Result<(Vec<f32>, u32, u32)> {
        let image = decode_image(image_bytes)?;
        let width = image.width;
        let height = image.height;
        let encoder = self.visual(model_name)?;
        let embedding = encoder.encode(&image)?;
        Ok((embedding, width, height))
    }

    pub fn encode_image_data(&self, model_name: &str, image: &RgbImageData) -> Result<Vec<f32>> {
        self.visual(model_name)?.encode(image)
    }

    pub fn encode_text(
        &self,
        model_name: &str,
        text: &str,
        language: Option<&str>,
    ) -> Result<Vec<f32>> {
        self.textual(model_name)?.encode(text, language)
    }

    pub fn detect_faces(
        &self,
        model_name: &str,
        min_score: f32,
        image_bytes: &[u8],
    ) -> Result<(FaceDetection, u32, u32)> {
        let image = decode_image(image_bytes)?;
        let detector = self.detector(model_name)?;
        let detection = detector.detect(&image, min_score)?;
        Ok((detection, image.width, image.height))
    }

    pub fn detect_and_recognize_faces(
        &self,
        model_name: &str,
        min_score: f32,
        image_bytes: &[u8],
    ) -> Result<FaceResult> {
        let image = decode_image(image_bytes)?;
        let detector = self.detector(model_name)?;
        let recognizer = self.recognizer(model_name)?;
        let faces = detect_and_recognize(&detector, &recognizer, &image, min_score)?;
        Ok(FaceResult {
            image_width: image.width,
            image_height: image.height,
            faces,
        })
    }

    pub fn detect_and_recognize_image(
        &self,
        model_name: &str,
        min_score: f32,
        image: &RgbImageData,
    ) -> Result<Vec<DetectedFace>> {
        let detector = self.detector(model_name)?;
        let recognizer = self.recognizer(model_name)?;
        detect_and_recognize(&detector, &recognizer, image, min_score)
    }

    pub fn predict(&self, request: &PipelineRequest, input: ModelInput) -> Result<Value> {
        validate_pipeline_request(request)?;
        let mut response = serde_json::Map::new();
        match &input {
            ModelInput::Image(image) => {
                if let Some(visual) = &request.clip.visual {
                    let embedding =
                        self.encode_image_data(&visual.model_name, image)?;
                    response.insert(
                        "clip".to_string(),
                        Value::String(serialize_embedding(&embedding)),
                    );
                }
                if request.clip.textual.is_some() {
                    return Err(anyhow!("textual model requires text input"));
                }
                let detection = &request.facial_recognition.detection;
                let recognition = &request.facial_recognition.recognition;
                if let Some(recognition) = recognition {
                    let detection = detection.as_ref().ok_or_else(|| {
                        anyhow!(
                            "FaceRecognizer depends on output of ('detection', 'facial-recognition')"
                        )
                    })?;
                    let detector = self.detector(&detection.model_name)?;
                    let recognizer = self.recognizer(&recognition.model_name)?;
                    let faces = detect_and_recognize(
                        &detector,
                        &recognizer,
                        image,
                        detection.options.min_score,
                    )?;
                    let faces_json = faces
                        .iter()
                        .map(|face| {
                            json!({
                                "boundingBox": {
                                    "x1": face.x1,
                                    "y1": face.y1,
                                    "x2": face.x2,
                                    "y2": face.y2,
                                },
                                "embedding": serialize_embedding(&face.embedding),
                                "score": face.score,
                            })
                        })
                        .collect::<Vec<_>>();
                    response.insert(
                        "facial-recognition".to_string(),
                        Value::Array(faces_json),
                    );
                } else if let Some(detection) = detection {
                    let detector = self.detector(&detection.model_name)?;
                    let found = detector.detect(image, detection.options.min_score)?;
                    let boxes = found
                        .boxes
                        .iter()
                        .map(|item| json!([item[0], item[1], item[2], item[3]]))
                        .collect::<Vec<_>>();
                    let scores = found
                        .scores
                        .iter()
                        .map(|value| json!(value))
                        .collect::<Vec<_>>();
                    let landmarks = found
                        .landmarks
                        .iter()
                        .map(|points| {
                            json!(points
                                .iter()
                                .map(|point| json!([point[0], point[1]]))
                                .collect::<Vec<_>>())
                        })
                        .collect::<Vec<_>>();
                    response.insert(
                        "facial-recognition".to_string(),
                        json!({
                            "boxes": boxes,
                            "scores": scores,
                            "landmarks": landmarks,
                        }),
                    );
                }
                response.insert("imageHeight".to_string(), json!(image.height));
                response.insert("imageWidth".to_string(), json!(image.width));
            }
            ModelInput::Text(text) => {
                if let Some(textual) = &request.clip.textual {
                    let embedding = self.encode_text(
                        &textual.model_name,
                        text,
                        textual.options.language.as_deref(),
                    )?;
                    response.insert(
                        "clip".to_string(),
                        Value::String(serialize_embedding(&embedding)),
                    );
                } else {
                    return Err(anyhow!("model task requires image input"));
                }
            }
        }
        if response.is_empty() {
            return Err(anyhow!("No model task requested."));
        }
        Ok(Value::Object(response))
    }

    pub fn has_tasks(request: &PipelineRequest) -> bool {
        request.clip.visual.is_some()
            || request.clip.textual.is_some()
            || request.facial_recognition.detection.is_some()
            || request.facial_recognition.recognition.is_some()
    }
}

fn validate_pipeline_request(request: &PipelineRequest) -> Result<()> {
    if !MlEngine::has_tasks(request) {
        return Err(anyhow!("No model task requested."));
    }
    if let Some(visual) = &request.clip.visual {
        match model_source(&visual.model_name).as_deref() {
            Some("openclip") | Some("mclip") => {}
            _ => return Err(anyhow!("Invalid request format.")),
        }
    }
    if let Some(textual) = &request.clip.textual {
        match model_source(&textual.model_name).as_deref() {
            Some("openclip") | Some("mclip") => {}
            _ => return Err(anyhow!("Invalid request format.")),
        }
    }
    if let Some(detection) = &request.facial_recognition.detection {
        if model_source(&detection.model_name).as_deref() != Some("insightface") {
            return Err(anyhow!("Invalid request format."));
        }
    }
    if let Some(recognition) = &request.facial_recognition.recognition {
        if model_source(&recognition.model_name).as_deref() != Some("insightface") {
            return Err(anyhow!("Invalid request format."));
        }
    }
    Ok(())
}
