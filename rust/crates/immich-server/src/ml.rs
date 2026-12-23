use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult};
use crate::routes_assets::{AssetRow, get_asset_row, resolve_asset_path};
use crate::state::AppState;

#[derive(Clone, Debug)]
pub struct MlRuntimeConfig {
    pub smart_search_enabled: bool,
    pub facial_recognition_enabled: bool,
    pub clip_model: String,
    pub face_model: String,
    pub min_score: f32,
    pub max_distance: f32,
    pub min_faces: usize,
    pub duplicate_detection_enabled: bool,
    pub duplicate_max_distance: f32,
}

pub async fn runtime_config(state: &AppState) -> ApiResult<MlRuntimeConfig> {
    let config = crate::routes_config::current_config(state).await?;
    let machine = config.get("machineLearning");
    let machine_enabled = state.config.machine_learning_enabled
        && machine
            .and_then(|value| value.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
    let clip = machine.and_then(|value| value.get("clip"));
    let clip_enabled = clip
        .and_then(|value| value.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let clip_model = clip
        .and_then(|value| value.get("modelName"))
        .and_then(Value::as_str)
        .unwrap_or("ViT-B-32__openai")
        .to_string();
    let face = machine.and_then(|value| value.get("facialRecognition"));
    let face_enabled = face
        .and_then(|value| value.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let face_model = face
        .and_then(|value| value.get("modelName"))
        .and_then(Value::as_str)
        .unwrap_or("buffalo_l")
        .to_string();
    let min_score = face
        .and_then(|value| value.get("minScore"))
        .and_then(Value::as_f64)
        .unwrap_or(0.7) as f32;
    let max_distance = face
        .and_then(|value| value.get("maxDistance"))
        .and_then(Value::as_f64)
        .unwrap_or(0.5) as f32;
    let min_faces = face
        .and_then(|value| value.get("minFaces"))
        .and_then(Value::as_u64)
        .unwrap_or(3) as usize;
    let duplicate = machine.and_then(|value| value.get("duplicateDetection"));
    let duplicate_enabled = machine_enabled
        && machine_enabled
        && clip_enabled
        && duplicate
            .and_then(|value| value.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let duplicate_max_distance = duplicate
        .and_then(|value| value.get("maxDistance"))
        .and_then(Value::as_f64)
        .unwrap_or(0.01) as f32;
    Ok(MlRuntimeConfig {
        smart_search_enabled: machine_enabled && clip_enabled,
        facial_recognition_enabled: machine_enabled && face_enabled,
        clip_model,
        face_model,
        min_score,
        max_distance,
        min_faces,
        duplicate_detection_enabled: duplicate_enabled,
        duplicate_max_distance,
    })
}

pub fn embedding_to_blob(embedding: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(embedding.len() * 4);
    for value in embedding {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

pub fn blob_to_embedding(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

pub fn cosine_distance(left: &[f32], right: &[f32]) -> f32 {
    if left.len() != right.len() {
        return f32::INFINITY;
    }
    let mut dot = 0.0f32;
    let mut left_norm = 0.0f32;
    let mut right_norm = 0.0f32;
    for (a, b) in left.iter().zip(right.iter()) {
        dot += a * b;
        left_norm += a * a;
        right_norm += b * b;
    }
    let denominator = (left_norm * right_norm).sqrt();
    if denominator <= 0.0 {
        1.0
    } else {
        1.0 - dot / denominator
    }
}

fn extract_video_frame(path: &Path) -> Result<Vec<u8>, String> {
    let ffmpeg = std::env::var("IMMICH_FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".to_string());
    let output = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale='min(1440,iw)':'min(1440,ih)':force_original_aspect_ratio=decrease",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() || output.stdout.is_empty() {
        return Err(format!(
            "ffmpeg video frame decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}

async fn ml_image_bytes(state: &AppState, asset: &AssetRow) -> ApiResult<Option<Vec<u8>>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT path FROM asset_file WHERE assetId = ?1 AND type = 'preview' ORDER BY isEdited DESC LIMIT 1",
            vec![turso::Value::Text(asset.id.clone())],
        )
        .await?;
    let preview_path = match rows.next().await? {
        Some(row) => crate::db::opt_text(&row, 0)?,
        None => None,
    };
    drop(rows);
    if let Some(path) = preview_path {
        let physical = crate::media_path::resolve_path(state, &path);
        if let Ok(bytes) = tokio::fs::read(&physical).await {
            if !bytes.is_empty() {
                return Ok(Some(bytes));
            }
        }
    }
    let original_path = resolve_asset_path(state, asset);
    if asset.asset_type == "VIDEO" {
        if !original_path.exists() {
            return Ok(None);
        }
        let result = tokio::task::spawn_blocking(move || extract_video_frame(&original_path))
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        return match result {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) => Err(ApiError::Internal(format!("Video decode failed: {error}"))),
        };
    }
    match tokio::fs::read(&original_path).await {
        Ok(bytes) if !bytes.is_empty() => Ok(Some(bytes)),
        _ => Ok(None),
    }
}

pub async fn enqueue_asset_ml_jobs(state: &AppState, asset_id: &str) -> ApiResult<()> {
    let config = runtime_config(state).await?;
    if config.smart_search_enabled {
        crate::jobs::enqueue(
            state,
            "smartSearch",
            "SmartSearch",
            json!({ "id": asset_id }),
        )
        .await?;
    }
    if config.facial_recognition_enabled {
        crate::jobs::enqueue(
            state,
            "faceDetection",
            "AssetDetectFaces",
            json!({ "id": asset_id }),
        )
        .await?;
    }
    Ok(())
}

pub async fn queue_smart_search_all(state: &AppState, force: bool) -> ApiResult<()> {
    let config = runtime_config(state).await?;
    if !config.smart_search_enabled {
        return Ok(());
    }
    if force {
        let conn = state.db.connect().await?;
        conn.execute("DELETE FROM smart_search", ()).await?;
        crate::vector_index::reset_state(&conn, "smart_search", 0).await?;
        drop(conn);
        crate::vector_index::invalidate(state, "smart_search").await?;
    }
    let sql = if force {
        "SELECT id FROM asset WHERE deletedAt IS NULL AND visibility != 'hidden'"
    } else {
        "SELECT a.id FROM asset a WHERE a.deletedAt IS NULL AND a.visibility != 'hidden' AND NOT EXISTS (SELECT 1 FROM smart_search s WHERE s.assetId = a.id)"
    };
    let conn = state.db.connect().await?;
    let mut rows = conn.query(sql, ()).await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(crate::db::text(&row, 0)?);
    }
    drop(rows);
    for id in ids {
        crate::jobs::enqueue(state, "smartSearch", "SmartSearch", json!({ "id": id })).await?;
    }
    Ok(())
}

pub async fn queue_detect_faces_all(state: &AppState, force: bool) -> ApiResult<()> {
    let config = runtime_config(state).await?;
    if !config.facial_recognition_enabled {
        return Ok(());
    }
    if force {
        let conn = state.db.connect().await?;
        conn.execute(
            "DELETE FROM face_search WHERE faceId IN (SELECT id FROM asset_face WHERE sourceType = 'machine-learning')",
            (),
        )
        .await?;
        conn.execute(
            "DELETE FROM asset_face WHERE sourceType = 'machine-learning'",
            (),
        )
        .await?;
        conn.execute(
            "DELETE FROM person WHERE NOT EXISTS (SELECT 1 FROM asset_face af WHERE af.personGroupId = person.personGroupId)",
            (),
        )
        .await?;
        crate::vector_index::reset_state(&conn, "face_search", 0).await?;
        drop(conn);
        crate::vector_index::invalidate(state, "face_search").await?;
    }
    let sql = if force {
        "SELECT id FROM asset WHERE deletedAt IS NULL AND visibility != 'hidden'"
    } else {
        "SELECT a.id FROM asset a LEFT JOIN asset_job_status s ON s.assetId = a.id WHERE a.deletedAt IS NULL AND a.visibility != 'hidden' AND (s.facesRecognizedAt IS NULL)"
    };
    let conn = state.db.connect().await?;
    let mut rows = conn.query(sql, ()).await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(crate::db::text(&row, 0)?);
    }
    drop(rows);
    for id in ids {
        crate::jobs::enqueue(state, "faceDetection", "AssetDetectFaces", json!({ "id": id })).await?;
    }
    Ok(())
}

pub async fn encode_clip_job(state: &AppState, asset_id: &str) -> ApiResult<()> {
    let config = runtime_config(state).await?;
    if !config.smart_search_enabled {
        return Ok(());
    }
    let Some(asset) = get_asset_row(state, asset_id).await? else {
        return Ok(());
    };
    if asset.deleted_at.is_some() || asset.visibility == "hidden" {
        return Ok(());
    }
    let Some(bytes) = ml_image_bytes(state, &asset).await? else {
        return Ok(());
    };
    let engine = state.ml.clone();
    let model = config.clip_model.clone();
    let result = tokio::task::spawn_blocking(move || engine.encode_image(&model, &bytes))
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let (embedding, _, _) =
        result.map_err(|error| ApiError::Internal(format!("Smart search failed: {error:#}")))?;
    let latest = runtime_config(state).await?;
    if !latest.smart_search_enabled || latest.clip_model != config.clip_model {
        return Ok(());
    }
    let conn = state.db.connect().await?;
    let mut existing_rows = conn
        .query(
            "SELECT 1 FROM smart_search WHERE assetId = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let existed = existing_rows.next().await?.is_some();
    drop(existing_rows);
    conn.execute(
        "INSERT INTO smart_search (assetId, embedding) VALUES (?1, ?2) ON CONFLICT(assetId) DO UPDATE SET embedding = excluded.embedding",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Blob(embedding_to_blob(&embedding)),
        ],
    )
    .await?;
    let generation = crate::vector_index::record_change(&conn, "smart_search", if existed { 0 } else { 1 }).await?;
    drop(conn);
    crate::vector_index::upsert(state, "smart_search", asset_id, &asset.owner_id, &embedding, generation).await?;
    if latest.duplicate_detection_enabled {
        crate::jobs::enqueue(
            state,
            "duplicateDetection",
            "AssetDetectDuplicates",
            json!({ "id": asset_id }),
        )
        .await?;
    }
    Ok(())
}

struct ExistingFace {
    id: String,
    image_width: i64,
    image_height: i64,
    x1: i64,
    y1: i64,
    x2: i64,
    y2: i64,
    source_type: String,
}

fn face_iou(
    a: (i64, i64, i64, i64, i64, i64),
    b: (i64, i64, i64, i64, i64, i64),
) -> f32 {
    let (ax1, ay1, ax2, ay2, aw, ah) = a;
    let (bx1, by1, bx2, by2, bw, bh) = b;
    if aw <= 0 || ah <= 0 || bw <= 0 || bh <= 0 {
        return 0.0;
    }
    let ax1 = ax1 as f32 / aw as f32;
    let ay1 = ay1 as f32 / ah as f32;
    let ax2 = ax2 as f32 / aw as f32;
    let ay2 = ay2 as f32 / ah as f32;
    let bx1 = bx1 as f32 / bw as f32;
    let by1 = by1 as f32 / bh as f32;
    let bx2 = bx2 as f32 / bw as f32;
    let by2 = by2 as f32 / bh as f32;
    let x1 = ax1.max(bx1);
    let y1 = ay1.max(by1);
    let x2 = ax2.min(bx2);
    let y2 = ay2.min(by2);
    let intersection = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let area_a = (ax2 - ax1).max(0.0) * (ay2 - ay1).max(0.0);
    let area_b = (bx2 - bx1).max(0.0) * (by2 - by1).max(0.0);
    let union = area_a + area_b - intersection;
    if union <= 0.0 {
        0.0
    } else {
        intersection / union
    }
}

pub async fn detect_faces_job(state: &AppState, asset_id: &str) -> ApiResult<()> {
    let config = runtime_config(state).await?;
    if !config.facial_recognition_enabled {
        return Ok(());
    }
    let Some(asset) = get_asset_row(state, asset_id).await? else {
        return Ok(());
    };
    if asset.deleted_at.is_some() || asset.visibility == "hidden" {
        return Ok(());
    }
    let Some(bytes) = ml_image_bytes(state, &asset).await? else {
        return Ok(());
    };
    let engine = state.ml.clone();
    let model = config.face_model.clone();
    let min_score = config.min_score;
    let result = tokio::task::spawn_blocking(move || {
        engine.detect_and_recognize_faces(&model, min_score, &bytes)
    })
    .await
    .map_err(|error| ApiError::Internal(error.to_string()))?;
    let result =
        result.map_err(|error| ApiError::Internal(format!("Face detection failed: {error:#}")))?;

    let conn = state.db.connect().await?;
    let mut cluster_rows = conn
        .query(
            "SELECT clusterGroupId FROM user WHERE id = ?1",
            vec![turso::Value::Text(asset.owner_id.clone())],
        )
        .await?;
    let cluster_group_id = match cluster_rows.next().await? {
        Some(row) => crate::db::text(&row, 0)?,
        None => String::new(),
    };
    drop(cluster_rows);
    let mut rows = conn
        .query(
            "SELECT id, imageWidth, imageHeight, boundingBoxX1, boundingBoxY1, boundingBoxX2, boundingBoxY2, sourceType FROM asset_face WHERE assetId = ?1 AND deletedAt IS NULL",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let mut existing = Vec::new();
    while let Some(row) = rows.next().await? {
        existing.push(ExistingFace {
            id: crate::db::text(&row, 0)?,
            image_width: crate::db::integer(&row, 1)?,
            image_height: crate::db::integer(&row, 2)?,
            x1: crate::db::integer(&row, 3)?,
            y1: crate::db::integer(&row, 4)?,
            x2: crate::db::integer(&row, 5)?,
            y2: crate::db::integer(&row, 6)?,
            source_type: crate::db::text(&row, 7)?,
        });
    }
    drop(rows);
    let mut ml_ids: HashSet<String> = existing
        .iter()
        .filter(|face| face.source_type == "machine-learning")
        .map(|face| face.id.clone())
        .collect();
    let mut faces_to_add = Vec::new();
    let mut embeddings = Vec::new();
    let now = crate::auth::now_iso();
    let width = result.image_width as i64;
    let height = result.image_height as i64;
    for face in &result.faces {
        let x1 = face.x1.round() as i64;
        let y1 = face.y1.round() as i64;
        let x2 = face.x2.round() as i64;
        let y2 = face.y2.round() as i64;
        let new_key = (x1, y1, x2, y2, width, height);
        let matched = existing
            .iter()
            .filter(|item| {
                face_iou(
                    new_key,
                    (
                        item.x1,
                        item.y1,
                        item.x2,
                        item.y2,
                        item.image_width,
                        item.image_height,
                    ),
                ) > 0.5
            })
            .min_by_key(|item| if item.source_type == "machine-learning" { 1 } else { 0 });
        if let Some(item) = matched {
            if item.source_type == "machine-learning" {
                ml_ids.remove(&item.id);
            }
            embeddings.push((item.id.clone(), face.embedding.clone()));
        } else {
            let face_id = uuid::Uuid::new_v4().to_string();
            faces_to_add.push((
                face_id.clone(),
                x1,
                y1,
                x2,
                y2,
            ));
            embeddings.push((face_id, face.embedding.clone()));
        }
    }
    let to_remove = ml_ids.into_iter().collect::<Vec<_>>();
    for face_id in &to_remove {
        conn.execute(
            "DELETE FROM asset_face WHERE id = ?1",
            vec![turso::Value::Text(face_id.clone())],
        )
        .await?;
    }
    for (face_id, x1, y1, x2, y2) in &faces_to_add {
        conn.execute(
            "INSERT INTO asset_face (id, assetId, personGroupId, imageWidth, imageHeight, boundingBoxX1, boundingBoxY1, boundingBoxX2, boundingBoxY2, sourceType, deletedAt, updatedAt, updateId, isVisible, ownerId, assetVisibility, assetDeletedAt) VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?8, 'machine-learning', NULL, ?9, ?10, 1, ?11, ?12, ?13)",
            vec![
                turso::Value::Text(face_id.clone()),
                turso::Value::Text(asset_id.to_string()),
                turso::Value::Integer(width),
                turso::Value::Integer(height),
                turso::Value::Integer(*x1),
                turso::Value::Integer(*y1),
                turso::Value::Integer(*x2),
                turso::Value::Integer(*y2),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(asset.owner_id.clone()),
                turso::Value::Text(asset.visibility.clone()),
                asset
                    .deleted_at
                    .clone()
                    .map(turso::Value::Text)
                    .unwrap_or(turso::Value::Null),
            ],
        )
        .await?;
    }
    for (face_id, embedding) in &embeddings {
        conn.execute(
            "INSERT INTO face_search (faceId, embedding) VALUES (?1, ?2) ON CONFLICT(faceId) DO UPDATE SET embedding = excluded.embedding",
            vec![
                turso::Value::Text(face_id.clone()),
                turso::Value::Blob(embedding_to_blob(embedding)),
            ],
        )
        .await?;
    }
    conn.execute(
        "INSERT INTO asset_job_status (assetId, facesRecognizedAt) VALUES (?1, ?2) ON CONFLICT(assetId) DO UPDATE SET facesRecognizedAt = excluded.facesRecognizedAt",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(now),
        ],
    )
    .await?;
    let face_delta = faces_to_add.len() as i64 - to_remove.len() as i64;
    if face_delta != 0 || !embeddings.is_empty() {
        let generation = crate::vector_index::record_change(&conn, "face_search", face_delta).await?;
        drop(conn);
        if !to_remove.is_empty() {
            crate::vector_index::remove(state, "face_search", &to_remove, generation).await?;
        }
        for (face_id, embedding) in &embeddings {
            crate::vector_index::upsert(state, "face_search", face_id, &cluster_group_id, embedding, generation).await?;
        }
        for (face_id, _, _, _, _) in &faces_to_add {
            crate::jobs::enqueue_if_absent(
                state,
                "facialRecognition",
                "FacialRecognition",
                json!({ "id": face_id, "deferred": false }),
            )
            .await?;
        }
        crate::jobs::enqueue_if_absent(
            state,
            "facialRecognition",
            "FacialRecognitionQueueAll",
            json!({ "force": false }),
        )
        .await?;
        return Ok(());
    }
    Ok(())
}

pub async fn queue_facial_recognition_all(state: &AppState, force: bool) -> ApiResult<()> {
    let config = runtime_config(state).await?;
    if !config.facial_recognition_enabled {
        return Ok(());
    }
    let conn = state.db.connect().await?;
    if !force {
        let mut waiting_rows = conn
            .query(
                "SELECT 1 FROM job_queue WHERE queue = 'facialRecognition' AND name = 'FacialRecognition' AND status = 'waiting' LIMIT 1",
                (),
            )
            .await?;
        let has_waiting = waiting_rows.next().await?.is_some();
        drop(waiting_rows);
        if has_waiting {
            return Ok(());
        }
    }
    if force {
        conn.execute(
            "UPDATE asset_face SET personGroupId = NULL WHERE sourceType = 'machine-learning'",
            (),
        )
        .await?;
        conn.execute(
            "DELETE FROM person WHERE NOT EXISTS (SELECT 1 FROM asset_face af WHERE af.personGroupId = person.personGroupId)",
            (),
        )
        .await?;
    }
    let mut rows = conn
        .query(
            "SELECT af.id FROM asset_face af JOIN asset a ON a.id = af.assetId WHERE af.deletedAt IS NULL AND af.personGroupId IS NULL AND af.sourceType = 'machine-learning' AND a.deletedAt IS NULL AND af.isVisible = 1",
            (),
        )
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(crate::db::text(&row, 0)?);
    }
    drop(rows);
    for id in ids {
        crate::jobs::enqueue(
            state,
            "facialRecognition",
            "FacialRecognition",
            json!({ "id": id, "deferred": false }),
        )
        .await?;
    }
    Ok(())
}

struct FaceZoom {
    visibility: String,
    file_created_at: String,
    cluster_group_id: String,
    embedding: Vec<f32>,
}

pub async fn recognize_face_job(state: &AppState, face_id: &str, _deferred: bool) -> ApiResult<()> {
    let config = runtime_config(state).await?;
    if !config.facial_recognition_enabled {
        return Ok(());
    }
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT af.personGroupId, af.sourceType, a.visibility, a.fileCreatedAt, u.clusterGroupId, fs.embedding, a.ownerId FROM asset_face af JOIN asset a ON a.id = af.assetId JOIN user u ON u.id = a.ownerId LEFT JOIN face_search fs ON fs.faceId = af.id WHERE af.id = ?1 AND af.deletedAt IS NULL AND a.deletedAt IS NULL",
            vec![turso::Value::Text(face_id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(());
    };
    let person_group_id = crate::db::opt_text(&row, 0)?;
    let source_type = crate::db::text(&row, 1)?;
    let visibility = crate::db::text(&row, 2)?;
    let file_created_at = crate::db::text(&row, 3)?;
    let cluster_group_id = crate::db::text(&row, 4)?;
    let embedding_blob = match row.get_value(5)? {
        turso::Value::Blob(bytes) => bytes,
        _ => Vec::new(),
    };
    let owner_id = crate::db::text(&row, 6)?;
    drop(rows);
    if source_type != "machine-learning" || person_group_id.is_some() {
        return Ok(());
    }
    if embedding_blob.is_empty() {
        return Err(ApiError::Internal(format!(
            "Face {face_id} does not have an embedding"
        )));
    }
    let embedding = blob_to_embedding(&embedding_blob);

    let zoom = FaceZoom {
        visibility,
        file_created_at,
        cluster_group_id: cluster_group_id.clone(),
        embedding: embedding.clone(),
    };

    let matches = search_faces(
        state,
        &zoom,
        config.max_distance,
        config.min_faces.max(1),
        false,
    )
    .await?;
    if config.min_faces > 1 && matches.len() <= 1 {
        return Ok(());
    }
    let is_core = matches.len() >= config.min_faces && zoom.visibility == "timeline";
    let mut target_group = matches.iter().find_map(|item| item.person_group_id.clone());
    if target_group.is_none() {
        let has_person = search_faces(state, &zoom, config.max_distance, 1, true).await?;
        target_group = has_person.first().and_then(|item| item.person_group_id.clone());
    }
    if target_group.is_none() && is_core {
        let now = crate::auth::now_iso();
        let person_group_id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO person_group (id, clusterGroupId, createdAt, createId, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            vec![
                turso::Value::Text(person_group_id.clone()),
                turso::Value::Text(cluster_group_id),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
        conn.execute(
            "INSERT INTO person (ownerId, personGroupId, createdAt, updatedAt, name, thumbnailPath, isHidden, birthDate, faceAssetId, isFavorite, color, updateId) VALUES (?1, ?2, ?3, ?4, '', '', 0, NULL, ?5, 0, NULL, ?6)",
            vec![
                turso::Value::Text(owner_id.clone()),
                turso::Value::Text(person_group_id.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(face_id.to_string()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
        crate::text_index::refresh_person(&conn, owner_id.as_str(), &person_group_id).await?;
        target_group = Some(person_group_id.clone());
        drop(conn);
        crate::jobs::enqueue(
            state,
            "thumbnailGeneration",
            "PersonGenerateThumbnail",
            json!({ "ownerId": owner_id, "personGroupId": person_group_id }),
        )
        .await?;
        let conn = state.db.connect().await?;
        if let Some(group) = target_group {
            conn.execute(
                "UPDATE asset_face SET personGroupId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                vec![
                    turso::Value::Text(group),
                    turso::Value::Text(crate::auth::now_iso()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(face_id.to_string()),
                ],
            )
            .await?;
        }
        return Ok(());
    }
    if let Some(group) = target_group {
        conn.execute(
            "UPDATE asset_face SET personGroupId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
            vec![
                turso::Value::Text(group),
                turso::Value::Text(crate::auth::now_iso()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(face_id.to_string()),
            ],
        )
        .await?;
    }
    Ok(())
}

struct FaceMatch {
    person_group_id: Option<String>,
}

async fn search_faces(
    state: &AppState,
    zoom: &FaceZoom,
    max_distance: f32,
    limit: usize,
    has_person: bool,
) -> ApiResult<Vec<FaceMatch>> {
    let scopes = vec![zoom.cluster_group_id.clone()];
    let indexed = crate::vector_index::search(
        state,
        "face_search",
        &scopes,
        &zoom.embedding,
        usize::MAX,
        true,
    )
    .await?;
    if let Some(hits) = indexed {
        let ids: Vec<String> = hits.iter().map(|hit| hit.id.clone()).collect();
        let mut metadata: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
        let conn = state.db.connect().await?;
        for chunk in ids.chunks(400) {
            let placeholders = (0..chunk.len())
                .map(|index| format!("?{}", index + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT af.id, af.personGroupId, p.birthDate FROM asset_face af JOIN asset a ON a.id = af.assetId JOIN user u ON u.id = a.ownerId LEFT JOIN person p ON p.personGroupId = af.personGroupId AND p.ownerId = af.ownerId WHERE af.id IN ({placeholders}) AND u.clusterGroupId = ?{} AND a.deletedAt IS NULL AND af.deletedAt IS NULL AND af.isVisible = 1",
                chunk.len() + 1
            );
            let mut params: Vec<turso::Value> = chunk
                .iter()
                .map(|id| turso::Value::Text(id.clone()))
                .collect();
            params.push(turso::Value::Text(zoom.cluster_group_id.clone()));
            let mut rows = conn.query(&sql, params).await?;
            while let Some(row) = rows.next().await? {
                let id = crate::db::text(&row, 0)?;
                metadata.insert(
                    id,
                    (
                        crate::db::opt_text(&row, 1)?,
                        crate::db::opt_text(&row, 2)?,
                    ),
                );
            }
        }
        let mut candidates = Vec::new();
        for hit in hits {
            if hit.distance > max_distance {
                continue;
            }
            let Some((person_group_id, birth_date)) = metadata.get(&hit.id) else {
                continue;
            };
            if has_person && person_group_id.is_none() {
                continue;
            }
            if let Some(birth_date) = birth_date {
                if birth_date.as_str() > zoom.file_created_at.as_str() {
                    continue;
                }
            }
            candidates.push((hit.distance, person_group_id.clone()));
        }
        candidates.sort_by(|left, right| {
            left.0
                .partial_cmp(&right.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        return Ok(candidates
            .into_iter()
            .take(limit)
            .map(|(_, person_group_id)| FaceMatch { person_group_id })
            .collect());
    }
    let conn = state.db.connect().await?;
    let sql = "SELECT af.personGroupId, fs.embedding, p.birthDate, p.ownerId FROM asset_face af JOIN asset a ON a.id = af.assetId JOIN user u ON u.id = a.ownerId JOIN face_search fs ON fs.faceId = af.id LEFT JOIN person p ON p.personGroupId = af.personGroupId AND p.ownerId = af.ownerId WHERE u.clusterGroupId = ?1 AND a.deletedAt IS NULL AND af.deletedAt IS NULL AND af.isVisible = 1";
    let mut rows = conn
        .query(
            sql,
            vec![turso::Value::Text(zoom.cluster_group_id.clone())],
        )
        .await?;
    let mut candidates = Vec::new();
    while let Some(row) = rows.next().await? {
        let person_group_id = crate::db::opt_text(&row, 0)?;
        if has_person && person_group_id.is_none() {
            continue;
        }
        let blob = match row.get_value(1)? {
            turso::Value::Blob(bytes) => bytes,
            _ => continue,
        };
        let birth_date = crate::db::opt_text(&row, 2)?;
        if let Some(birth_date) = birth_date {
            if birth_date.as_str() > zoom.file_created_at.as_str() {
                continue;
            }
        }
        let embedding = blob_to_embedding(&blob);
        let distance = cosine_distance(&zoom.embedding, &embedding);
        if distance <= max_distance {
            candidates.push((distance, person_group_id));
        }
    }
    drop(rows);
    candidates.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(candidates
        .into_iter()
        .take(limit)
        .map(|(_, person_group_id)| FaceMatch { person_group_id })
        .collect())
}

pub async fn generate_person_thumbnail(
    state: &AppState,
    owner_id: &str,
    person_group_id: &str,
) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT p.faceAssetId, af.boundingBoxX1, af.boundingBoxY1, af.boundingBoxX2, af.boundingBoxY2, af.imageWidth, af.imageHeight, a.id FROM person p JOIN asset_face af ON af.id = p.faceAssetId JOIN asset a ON a.id = af.assetId WHERE p.ownerId = ?1 AND p.personGroupId = ?2",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Text(person_group_id.to_string()),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(());
    };
    let _face_asset_id = crate::db::opt_text(&row, 0)?;
    let x1 = crate::db::integer(&row, 1)? as f32;
    let y1 = crate::db::integer(&row, 2)? as f32;
    let x2 = crate::db::integer(&row, 3)? as f32;
    let y2 = crate::db::integer(&row, 4)? as f32;
    let image_width = crate::db::integer(&row, 5)? as f32;
    let image_height = crate::db::integer(&row, 6)? as f32;
    let asset_id = crate::db::text(&row, 7)?;
    drop(rows);
    let Some(asset) = get_asset_row(state, &asset_id).await? else {
        return Ok(());
    };
    let Some(bytes) = ml_image_bytes(state, &asset).await? else {
        return Ok(());
    };
    let output = state
        .config
        .media_location
        .join("thumbs")
        .join(owner_id)
        .join(format!("{person_group_id}.jpeg"));
    let output_clone = output.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let image = immich_ml::image_ops::decode_image(&bytes).map_err(|error| error.to_string())?;
        let buffer = image.to_buffer();
        let width = buffer.width();
        let height = buffer.height();
        let sx = width as f32 / image_width.max(1.0);
        let sy = height as f32 / image_height.max(1.0);
        let left_x = (x1.min(x2) * sx).clamp(0.0, width as f32);
        let upper_y = (y1.min(y2) * sy).clamp(0.0, height as f32);
        let right_x = (x1.max(x2) * sx).clamp(0.0, width as f32);
        let lower_y = (y1.max(y2) * sy).clamp(0.0, height as f32);
        let half_width = (right_x - left_x) / 2.0;
        let half_height = (lower_y - upper_y) / 2.0;
        let middle_x = (left_x + half_width).round() as i64;
        let middle_y = (upper_y + half_height).round() as i64;
        let target_half = (half_width.max(half_height) * 1.1).floor() as i64;
        let max_half = target_half
            .min(middle_x)
            .min(middle_y)
            .min(width as i64 - 1 - middle_x)
            .min(height as i64 - 1 - middle_y);
        let (left, upper, side) = if max_half > 0 {
            (
                (middle_x - max_half) as u32,
                (middle_y - max_half) as u32,
                (max_half * 2) as u32,
            )
        } else {
            let side = width.min(height);
            ((width - side) / 2, (height - side) / 2, side)
        };
        let mut crop = image::GenericImageView::view(&buffer, left, upper, side, side).to_image();
        let size = 250u32;
        crop = image::imageops::resize(&crop, size, size, image::imageops::FilterType::Lanczos3);
        if let Some(parent) = output_clone.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        crop.save_with_format(&output_clone, image::ImageFormat::Jpeg)
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .await
    .map_err(|error| ApiError::Internal(error.to_string()))?;
    if result.is_err() {
        return Ok(());
    }
    let conn = state.db.connect().await?;
    let logical_output = crate::media_path::logical_path(state, &output);
    conn.execute(
        "UPDATE person SET thumbnailPath = ?1, updatedAt = ?2, updateId = ?3 WHERE ownerId = ?4 AND personGroupId = ?5",
        vec![
            turso::Value::Text(logical_output),
            turso::Value::Text(crate::auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(owner_id.to_string()),
            turso::Value::Text(person_group_id.to_string()),
        ],
    )
    .await?;
    Ok(())
}

pub async fn duplicate_detection_job(state: &AppState, asset_id: &str) -> ApiResult<()> {
    let config = runtime_config(state).await?;
    if !config.duplicate_detection_enabled {
        return Ok(());
    }
    let Some(asset) = get_asset_row(state, asset_id).await? else {
        return Ok(());
    };
    if asset.deleted_at.is_some() || asset.visibility == "hidden" {
        return Ok(());
    }
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT embedding FROM smart_search WHERE assetId = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let embedding = match rows.next().await? {
        Some(row) => match row.get_value(0)? {
            turso::Value::Blob(bytes) => blob_to_embedding(&bytes),
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    drop(rows);
    if embedding.is_empty() {
        return Ok(());
    }
    let mut rows = conn
        .query(
            "SELECT s.assetId, s.embedding FROM smart_search s JOIN asset a ON a.id = s.assetId WHERE a.ownerId = ?1 AND a.deletedAt IS NULL AND a.id != ?2 AND a.visibility != 'hidden'",
            vec![
                turso::Value::Text(asset.owner_id.clone()),
                turso::Value::Text(asset_id.to_string()),
            ],
        )
        .await?;
    let mut best: Option<(f32, String)> = None;
    while let Some(row) = rows.next().await? {
        let other_id = crate::db::text(&row, 0)?;
        let other = match row.get_value(1)? {
            turso::Value::Blob(bytes) => blob_to_embedding(&bytes),
            _ => continue,
        };
        let distance = cosine_distance(&embedding, &other);
        if distance <= config.duplicate_max_distance
            && best.as_ref().is_none_or(|(current, _)| distance < *current)
        {
            best = Some((distance, other_id));
        }
    }
    drop(rows);
    if let Some((_, other_id)) = best {
        let duplicate_id = if let Some(existing) = &asset.duplicate_id {
            existing.clone()
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        conn.execute(
            "UPDATE asset SET duplicateId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4 OR id = ?5",
            vec![
                turso::Value::Text(duplicate_id),
                turso::Value::Text(crate::auth::now_iso()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(asset_id.to_string()),
                turso::Value::Text(other_id),
            ],
        )
        .await?;
    }
    conn.execute(
        "INSERT INTO asset_job_status (assetId, duplicatesDetectedAt) VALUES (?1, ?2) ON CONFLICT(assetId) DO UPDATE SET duplicatesDetectedAt = excluded.duplicatesDetectedAt",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(crate::auth::now_iso()),
        ],
    )
    .await?;
    Ok(())
}
