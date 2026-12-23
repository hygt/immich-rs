use std::sync::Mutex;

use anyhow::{Result, anyhow, bail};
use ort::value::TensorElementType;

use crate::download::{MlSettings, ensure_model, model_source};
use crate::image_ops::{
    RgbImageData, letterbox, normalized_chw_f32_scaled, rgb_to_chw_u8, warp_affine_rgb,
};
use crate::session::{InputSpec, create_session, extract_output_f32, session_inputs};

pub const FACE_DETECTION_SIZE: u32 = 640;
const DET_STRIDES: [u32; 3] = [8, 16, 32];
const ANCHORS_PER_CELL: usize = 2;
const ALIGNED_SIZE: u32 = 112;
const ARCFACE_DST: [[f32; 2]; 5] = [
    [38.2946, 51.6963],
    [73.5318, 51.5014],
    [56.0252, 71.7366],
    [41.5493, 92.3655],
    [70.7299, 92.2041],
];

#[derive(Clone, Debug)]
pub struct DetectedFace {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub score: f32,
    pub landmarks: [[f32; 2]; 5],
    pub embedding: Vec<f32>,
}

#[derive(Clone, Debug)]
pub struct FaceDetection {
    pub boxes: Vec<[f32; 4]>,
    pub scores: Vec<f32>,
    pub landmarks: Vec<[[f32; 2]; 5]>,
}

pub struct FaceDetector {
    session: Mutex<ort::session::Session>,
    input: InputSpec,
    output_names: Vec<String>,
}

impl FaceDetector {
    pub fn load(settings: &MlSettings, model_name: &str) -> Result<Self> {
        if model_source(model_name) != Some("insightface") {
            bail!("'{model_name}' is not an InsightFace model");
        }
        let cache_dir =
            ensure_model(settings, "facial-recognition", model_name, &["detection"], false, "detection/model.onnx")?;
        let model_path = cache_dir.join("detection").join("model.onnx");
        let session = create_session(&model_path, settings, 2, Some(&cache_dir))?;
        let inputs = session_inputs(&session);
        let input = inputs
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("face detection model has no inputs"))?;
        let output_names = crate::session::session_output_names(&session);
        tracing::debug!(
            model = model_name,
            ?input,
            ?output_names,
            "loaded face detection model"
        );
        Ok(Self {
            session: Mutex::new(session),
            input,
            output_names,
        })
    }

    pub fn detect(&self, image: &RgbImageData, min_score: f32) -> Result<FaceDetection> {
        let (canvas, scale) = letterbox(image, FACE_DETECTION_SIZE);
        let normalized_input = self.input.dtype == TensorElementType::Uint8;
        let channels_first =
            normalized_input && self.input.shape.len() == 4 && self.input.shape[1] == 3;
        let size = FACE_DETECTION_SIZE as usize;
        let tensor = if normalized_input {
            if channels_first {
                crate::session::tensor_from_u8(
                    vec![1, 3, size, size],
                    rgb_to_chw_u8(&canvas),
                )?
            } else {
                crate::session::tensor_from_u8(
                    vec![1, size, size, 3],
                    canvas.data.clone(),
                )?
            }
        } else {
            crate::session::tensor_from_f32(
                vec![1, 3, size, size],
                normalized_chw_f32_scaled(&canvas, 127.5, 128.0),
            )?
        };
        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow!("face detector lock poisoned"))?;
        let outputs = session.run(ort::inputs![self.input.name.as_str() => tensor])?;
        let mut heads = Vec::with_capacity(self.output_names.len());
        for name in &self.output_names {
            let (_, data) = extract_output_f32(&outputs, name)?;
            heads.push(data);
        }
        let (scores, boxes, kps) = decode_scrfd(&heads, FACE_DETECTION_SIZE);
        let mut filtered_scores = Vec::new();
        let mut filtered_boxes = Vec::new();
        let mut filtered_kps = Vec::new();
        for index in 0..scores.len() {
            let score = scores[index];
            if score >= min_score {
                let box_coords = boxes[index];
                let mut scaled_box = [
                    box_coords[0] / scale,
                    box_coords[1] / scale,
                    box_coords[2] / scale,
                    box_coords[3] / scale,
                ];
                for value in &mut scaled_box {
                    *value = value.round();
                }
                let mut kp = kps[index];
                for point in &mut kp {
                    point[0] /= scale;
                    point[1] /= scale;
                }
                filtered_scores.push(score);
                filtered_boxes.push(scaled_box);
                filtered_kps.push(kp);
            }
        }
        let keep = nms(&filtered_boxes, &filtered_scores, 0.4);
        let boxes = keep
            .iter()
            .map(|index| filtered_boxes[*index])
            .collect::<Vec<_>>();
        let scores = keep
            .iter()
            .map(|index| filtered_scores[*index])
            .collect::<Vec<_>>();
        let landmarks = keep
            .iter()
            .map(|index| filtered_kps[*index])
            .collect::<Vec<_>>();
        Ok(FaceDetection {
            boxes,
            scores,
            landmarks,
        })
    }
}

struct AnchorCenter {
    x: f32,
    y: f32,
}

fn anchor_centers(size: u32, stride: u32) -> Vec<AnchorCenter> {
    let cells = size / stride;
    let mut centers = Vec::with_capacity((cells * cells) as usize * ANCHORS_PER_CELL);
    for row in 0..cells {
        for col in 0..cells {
            let center = AnchorCenter {
                x: (col * stride) as f32,
                y: (row * stride) as f32,
            };
            for _ in 0..ANCHORS_PER_CELL {
                centers.push(AnchorCenter {
                    x: center.x,
                    y: center.y,
                });
            }
        }
    }
    centers
}

fn decode_scrfd(
    heads: &[Vec<f32>],
    size: u32,
) -> (Vec<f32>, Vec<[f32; 4]>, Vec<[[f32; 2]; 5]>) {
    let levels = DET_STRIDES.len();
    let mut all_scores = Vec::new();
    let mut all_boxes = Vec::new();
    let mut all_kps = Vec::new();
    if heads.len() < levels * 3 {
        return (all_scores, all_boxes, all_kps);
    }
    for (level, stride) in DET_STRIDES.iter().enumerate() {
        let stride = *stride;
        let centers = anchor_centers(size, stride);
        let count = centers.len();
        let score_head = &heads[level];
        let distance_head = &heads[level + levels];
        let offset_head = &heads[level + 2 * levels];
        if score_head.len() < count
            || distance_head.len() < count * 4
            || offset_head.len() < count * 10
        {
            continue;
        }
        for (anchor, center) in centers.iter().enumerate() {
            let score = score_head[anchor];
            let distance = &distance_head[anchor * 4..anchor * 4 + 4];
            let x1 = center.x - distance[0] * stride as f32;
            let y1 = center.y - distance[1] * stride as f32;
            let x2 = center.x + distance[2] * stride as f32;
            let y2 = center.y + distance[3] * stride as f32;
            let offsets = &offset_head[anchor * 10..anchor * 10 + 10];
            let mut kps = [[0.0f32; 2]; 5];
            for point in 0..5 {
                kps[point][0] = center.x + offsets[point * 2] * stride as f32;
                kps[point][1] = center.y + offsets[point * 2 + 1] * stride as f32;
            }
            all_scores.push(score);
            all_boxes.push([x1, y1, x2, y2]);
            all_kps.push(kps);
        }
    }
    (all_scores, all_boxes, all_kps)
}

fn iou(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = a[2].min(b[2]);
    let y2 = a[3].min(b[3]);
    let intersection = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let area_a = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let area_b = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    let union = area_a + area_b - intersection;
    if union <= 0.0 {
        0.0
    } else {
        intersection / union
    }
}

fn nms(boxes: &[[f32; 4]], scores: &[f32], threshold: f32) -> Vec<usize> {
    let mut order = (0..boxes.len()).collect::<Vec<_>>();
    order.sort_by(|left, right| {
        scores[*right]
            .partial_cmp(&scores[*left])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut keep = Vec::new();
    for index in order {
        if scores[index] <= 0.0 {
            continue;
        }
        let mut overlaps = false;
        for kept in &keep {
            if iou(&boxes[index], &boxes[*kept]) > threshold {
                overlaps = true;
                break;
            }
        }
        if !overlaps {
            keep.push(index);
        }
    }
    keep
}

pub struct FaceRecognizer {
    session: Mutex<ort::session::Session>,
    input: InputSpec,
    output_name: String,
}

impl FaceRecognizer {
    pub fn load(settings: &MlSettings, model_name: &str) -> Result<Self> {
        if model_source(model_name) != Some("insightface") {
            bail!("'{model_name}' is not an InsightFace model");
        }
        let cache_dir = ensure_model(
            settings,
            "facial-recognition",
            model_name,
            &["recognition"],
            false,
            "recognition/model.onnx",
        )?;
        let model_path = cache_dir.join("recognition").join("model.onnx");
        let session = create_session(&model_path, settings, 2, Some(&cache_dir))?;
        let inputs = session_inputs(&session);
        let input = inputs
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("face recognition model has no inputs"))?;
        let output_name = crate::session::session_output_names(&session)
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("face recognition model has no outputs"))?;
        tracing::debug!(
            model = model_name,
            ?input,
            ?output_name,
            "loaded face recognition model"
        );
        Ok(Self {
            session: Mutex::new(session),
            input,
            output_name,
        })
    }

    pub fn recognize(
        &self,
        image: &RgbImageData,
        detection: &FaceDetection,
    ) -> Result<Vec<DetectionEmbedding>> {
        if detection.boxes.is_empty() {
            return Ok(Vec::new());
        }
        let mut results = Vec::with_capacity(detection.boxes.len());
        for (index, landmarks) in detection.landmarks.iter().enumerate() {
            let crop = align_face(image, landmarks);
            let normalized_input = self.input.dtype == TensorElementType::Uint8;
            let channels_first =
                normalized_input && self.input.shape.len() == 4 && self.input.shape[1] == 3;
            let tensor = if normalized_input {
                if channels_first {
                    crate::session::tensor_from_u8(
                        vec![1, 3, ALIGNED_SIZE as usize, ALIGNED_SIZE as usize],
                        rgb_to_chw_u8(&crop),
                    )?
                } else {
                    crate::session::tensor_from_u8(
                        vec![1, ALIGNED_SIZE as usize, ALIGNED_SIZE as usize, 3],
                        crop.data.clone(),
                    )?
                }
            } else {
                crate::session::tensor_from_f32(
                    vec![1, 3, ALIGNED_SIZE as usize, ALIGNED_SIZE as usize],
                    normalized_chw_f32_scaled(&crop, 127.5, 127.5),
                )?
            };
            let mut session = self
                .session
                .lock()
                .map_err(|_| anyhow!("face recognizer lock poisoned"))?;
            let outputs = session.run(ort::inputs![self.input.name.as_str() => tensor])?;
            let (_, embedding) = extract_output_f32(&outputs, &self.output_name)?;
            results.push(DetectionEmbedding {
                box_coords: detection.boxes[index],
                score: detection.scores[index],
                embedding,
            });
        }
        Ok(results)
    }
}

pub struct DetectionEmbedding {
    pub box_coords: [f32; 4],
    pub score: f32,
    pub embedding: Vec<f32>,
}

fn umeyama(src: &[[f32; 2]; 5], dst: &[[f32; 2]; 5]) -> [[f32; 3]; 2] {
    let mut src_mean = [0.0f32; 2];
    let mut dst_mean = [0.0f32; 2];
    for i in 0..5 {
        src_mean[0] += src[i][0];
        src_mean[1] += src[i][1];
        dst_mean[0] += dst[i][0];
        dst_mean[1] += dst[i][1];
    }
    src_mean[0] /= 5.0;
    src_mean[1] /= 5.0;
    dst_mean[0] /= 5.0;
    dst_mean[1] /= 5.0;
    let mut a = 0.0f32;
    let mut b = 0.0f32;
    let mut variance = 0.0f32;
    for i in 0..5 {
        let sx = src[i][0] - src_mean[0];
        let sy = src[i][1] - src_mean[1];
        let dx = dst[i][0] - dst_mean[0];
        let dy = dst[i][1] - dst_mean[1];
        a += dx * sx + dy * sy;
        b += dy * sx - dx * sy;
        variance += sx * sx + sy * sy;
    }
    let radius = (a * a + b * b).sqrt();
    if radius < 1e-12 || variance < 1e-12 {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    }
    let cos = a / radius;
    let sin = b / radius;
    let scale = radius / variance;
    let tx = dst_mean[0] - scale * (cos * src_mean[0] - sin * src_mean[1]);
    let ty = dst_mean[1] - scale * (sin * src_mean[0] + cos * src_mean[1]);
    [
        [scale * cos, -scale * sin, tx],
        [scale * sin, scale * cos, ty],
    ]
}

fn align_face(image: &RgbImageData, landmarks: &[[f32; 2]; 5]) -> RgbImageData {
    let matrix = umeyama(landmarks, &ARCFACE_DST);
    warp_affine_rgb(image, matrix, ALIGNED_SIZE, ALIGNED_SIZE)
}

pub fn detect_and_recognize(
    detector: &FaceDetector,
    recognizer: &FaceRecognizer,
    image: &RgbImageData,
    min_score: f32,
) -> Result<Vec<DetectedFace>> {
    let detection = detector.detect(image, min_score)?;
    let embeddings = recognizer.recognize(image, &detection)?;
    Ok(embeddings
        .into_iter()
        .enumerate()
        .map(|(index, item)| DetectedFace {
            x1: item.box_coords[0],
            y1: item.box_coords[1],
            x2: item.box_coords[2],
            y2: item.box_coords[3],
            score: item.score,
            landmarks: detection.landmarks[index],
            embedding: item.embedding,
        })
        .collect())
}

pub fn serialize_embedding(embedding: &[f32]) -> String {
    serde_json::to_string(embedding).unwrap_or_else(|_| "[]".to_string())
}
