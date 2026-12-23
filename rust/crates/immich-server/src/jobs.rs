use std::time::Duration;

use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub const QUEUES: &[&str] = &[
    "thumbnailGeneration",
    "metadataExtraction",
    "videoConversion",
    "faceDetection",
    "facialRecognition",
    "smartSearch",
    "duplicateDetection",
    "backgroundTask",
    "storageTemplateMigration",
    "migration",
    "search",
    "sidecar",
    "library",
    "notifications",
    "backupDatabase",
    "ocr",
    "workflow",
    "integrityCheck",
    "editor",
];

pub async fn is_paused(state: &AppState, queue: &str) -> ApiResult<bool> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT paused FROM job_queue_state WHERE name = ?1",
            vec![turso::Value::Text(queue.to_string())],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(crate::db::integer(&row, 0)? != 0),
        None => Ok(false),
    }
}

pub async fn set_paused(state: &AppState, queue: &str, paused: bool) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO job_queue_state (name, paused) VALUES (?1, ?2)
         ON CONFLICT(name) DO UPDATE SET paused = excluded.paused",
        vec![
            turso::Value::Text(queue.to_string()),
            turso::Value::Integer(i64::from(paused)),
        ],
    )
    .await?;
    Ok(())
}

pub async fn enqueue_if_absent(
    state: &AppState,
    queue: &str,
    name: &str,
    data: Value,
) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let data_text = if data.is_null() {
        None
    } else {
        Some(data.to_string())
    };
    let mut rows = conn
        .query(
            "SELECT 1 FROM job_queue WHERE queue = ?1 AND name = ?2 AND status IN ('waiting', 'active') AND COALESCE(data, '') = COALESCE(?3, '') LIMIT 1",
            vec![
                turso::Value::Text(queue.to_string()),
                turso::Value::Text(name.to_string()),
                data_text
                    .clone()
                    .map(turso::Value::Text)
                    .unwrap_or(turso::Value::Null),
            ],
        )
        .await?;
    if rows.next().await?.is_some() {
        return Ok(());
    }
    drop(rows);
    let now = crate::auth::now_iso();
    conn.execute(
        "INSERT INTO job_queue (id, queue, name, data, status, attempts, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, 'waiting', 0, ?5, ?5)",
        vec![
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(queue.to_string()),
            turso::Value::Text(name.to_string()),
            data_text
                .map(turso::Value::Text)
                .unwrap_or(turso::Value::Null),
            turso::Value::Text(now),
        ],
    )
    .await?;
    Ok(())
}

pub async fn enqueue(state: &AppState, queue: &str, name: &str, data: Value) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let now = crate::auth::now_iso();
    let data_text = if data.is_null() {
        None
    } else {
        Some(data.to_string())
    };
    conn.execute(
        "INSERT INTO job_queue (id, queue, name, data, status, attempts, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, 'waiting', 0, ?5, ?5)",
        vec![
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(queue.to_string()),
            turso::Value::Text(name.to_string()),
            data_text
                .map(turso::Value::Text)
                .unwrap_or(turso::Value::Null),
            turso::Value::Text(now),
        ],
    )
    .await?;
    Ok(())
}

async fn queue_counts_inner(state: &AppState, queue: &str) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let paused = is_paused(state, queue).await?;
    let mut rows = conn
        .query(
            "SELECT status, COUNT(*) FROM job_queue WHERE queue = ?1 GROUP BY status",
            vec![turso::Value::Text(queue.to_string())],
        )
        .await?;
    let mut active = 0i64;
    let mut waiting = 0i64;
    let mut failed = 0i64;
    let mut completed = 0i64;
    let mut delayed = 0i64;
    while let Some(row) = rows.next().await? {
        let status = crate::db::text(&row, 0)?;
        let count = crate::db::integer(&row, 1)?;
        match status.as_str() {
            "active" => active = count,
            "waiting" => waiting = count,
            "failed" => failed = count,
            "completed" => completed = count,
            "delayed" => delayed = count,
            _ => {}
        }
    }
    Ok(json!({
        "jobCounts": {
            "active": active,
            "completed": completed,
            "delayed": delayed,
            "failed": failed,
            "paused": if paused { waiting } else { 0 },
            "waiting": waiting,
            "waitingChildren": 0,
        },
        "queueStatus": {
            "isActive": !paused,
            "isPaused": paused,
        }
    }))
}

pub async fn queue_counts(state: &AppState, queue: &str) -> ApiResult<Value> {
    queue_counts_inner(state, queue).await
}

pub async fn all_queue_counts(state: &AppState) -> ApiResult<Value> {
    let mut map = serde_json::Map::new();
    for queue in QUEUES {
        map.insert(
            (*queue).to_string(),
            queue_counts_inner(state, queue).await?,
        );
    }
    Ok(Value::Object(map))
}

pub async fn queue_list(state: &AppState) -> ApiResult<Value> {
    let mut out = Vec::new();
    for queue in QUEUES {
        let counts = queue_counts_inner(state, queue).await?;
        out.push(json!({
            "name": queue,
            "isPaused": counts["queueStatus"]["isPaused"],
            "jobCounts": counts["jobCounts"],
            "statistics": counts["jobCounts"],
        }));
    }
    Ok(Value::Array(out))
}

pub async fn empty_queue(state: &AppState, queue: &str) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM job_queue WHERE queue = ?1 AND status != 'active'",
        vec![turso::Value::Text(queue.to_string())],
    )
    .await?;
    Ok(())
}

pub async fn clear_failed(state: &AppState, queue: &str) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM job_queue WHERE queue = ?1 AND status = 'failed'",
        vec![turso::Value::Text(queue.to_string())],
    )
    .await?;
    Ok(())
}

pub async fn start_queue(state: &AppState, queue: &str, force: bool) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let sql = match queue {
        "metadataExtraction" => {
            if force {
                "SELECT a.id FROM asset a WHERE a.deletedAt IS NULL"
            } else {
                "SELECT a.id FROM asset a LEFT JOIN asset_job_status s ON s.assetId = a.id WHERE a.deletedAt IS NULL AND s.metadataExtractedAt IS NULL"
            }
        }
        "thumbnailGeneration" => {
            if force {
                "SELECT a.id FROM asset a WHERE a.deletedAt IS NULL"
            } else {
                "SELECT a.id FROM asset a LEFT JOIN asset_job_status s ON s.assetId = a.id WHERE a.deletedAt IS NULL AND a.thumbhash IS NULL AND s.thumbnailsGeneratedAt IS NULL"
            }
        }
        "storageTemplateMigration" => "SELECT a.id FROM asset a WHERE a.deletedAt IS NULL",
        "smartSearch" => {
            return crate::jobs::enqueue(
                state,
                "smartSearch",
                "SmartSearchQueueAll",
                json!({ "force": force }),
            ).await;
        }
        "faceDetection" => {
            return crate::jobs::enqueue(
                state,
                "faceDetection",
                "AssetDetectFacesQueueAll",
                json!({ "force": force }),
            ).await;
        }
        "facialRecognition" => {
            return crate::jobs::enqueue(
                state,
                "facialRecognition",
                "FacialRecognitionQueueAll",
                json!({ "force": force }),
            ).await;
        }
        "duplicateDetection" => {
            return crate::jobs::enqueue(
                state,
                "duplicateDetection",
                "AssetDetectDuplicatesQueueAll",
                json!({ "force": force }),
            ).await;
        }
        _ => return Ok(()),
    };
    let mut rows = conn.query(sql, ()).await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(crate::db::text(&row, 0)?);
    }
    drop(rows);
    let job_name = match queue {
        "metadataExtraction" => "AssetExtractMetadata",
        "thumbnailGeneration" => "AssetGenerateThumbnails",
        "storageTemplateMigration" => "StorageTemplateMigrationSingle",
        _ => return Ok(()),
    };
    for id in ids {
        enqueue(state, queue, job_name, json!({ "id": id })).await?;
    }
    if queue == "thumbnailGeneration" {
        let people_sql = if force {
            "SELECT ownerId, personGroupId FROM person"
        } else {
            "SELECT ownerId, personGroupId FROM person WHERE thumbnailPath = ''"
        };
        let mut people_rows = conn.query(people_sql, ()).await?;
        let mut people = Vec::new();
        while let Some(row) = people_rows.next().await? {
            people.push((crate::db::text(&row, 0)?, crate::db::text(&row, 1)?));
        }
        drop(people_rows);
        for (owner_id, person_group_id) in people {
            enqueue(
                state,
                "thumbnailGeneration",
                "PersonGenerateThumbnail",
                json!({ "ownerId": owner_id, "personGroupId": person_group_id }),
            )
            .await?;
        }
    }
    Ok(())
}

async fn recover_interrupted_jobs(state: &AppState) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE job_queue SET status = 'waiting', startedAt = NULL, updatedAt = ?1 WHERE status = 'active'",
        vec![turso::Value::Text(crate::auth::now_iso())],
    )
    .await?;
    Ok(())
}

pub fn spawn_worker(state: AppState) {
    tokio::spawn(async move {
        if let Err(error) = recover_interrupted_jobs(&state).await {
            tracing::warn!("failed to recover interrupted jobs: {}", error.message());
        }
        loop {
            match process_next(&state).await {
                Ok(true) => {}
                Ok(false) => tokio::time::sleep(Duration::from_millis(25)).await,
                Err(error) => {
                    tracing::warn!("job worker error: {}", error.message());
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    });
}

struct QueueJob {
    id: String,
    name: String,
    data: Value,
}

async fn process_next(state: &AppState) -> ApiResult<bool> {
    let Some(job) = claim_next(state).await? else {
        return Ok(false);
    };
    let result = run_job(state, &job).await;
    let conn = state.db.connect().await?;
    let now = crate::auth::now_iso();
    match result {
        Ok(()) => {
            conn.execute(
                "UPDATE job_queue SET status = 'completed', completedAt = ?1, updatedAt = ?1 WHERE id = ?2",
                vec![
                    turso::Value::Text(now),
                    turso::Value::Text(job.id.clone()),
                ],
            )
            .await?;
        }
        Err(error) => {
            conn.execute(
                "UPDATE job_queue SET status = 'failed', error = ?1, completedAt = ?2, updatedAt = ?2, attempts = attempts + 1 WHERE id = ?3",
                vec![
                    turso::Value::Text(error.message().to_string()),
                    turso::Value::Text(now),
                    turso::Value::Text(job.id.clone()),
                ],
            )
            .await?;
        }
    }
    Ok(true)
}

async fn claim_next(state: &AppState) -> ApiResult<Option<QueueJob>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT j.id, j.name, j.data FROM job_queue j LEFT JOIN job_queue_state s ON s.name = j.queue WHERE j.status = 'waiting' AND COALESCE(s.paused, 0) = 0 ORDER BY j.createdAt LIMIT 1",
            (),
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    let id = crate::db::text(&row, 0)?;
    let name = crate::db::text(&row, 1)?;
    let data_text = crate::db::opt_text(&row, 2)?;
    drop(rows);
    let now = crate::auth::now_iso();
    conn.execute(
        "UPDATE job_queue SET status = 'active', startedAt = ?1, updatedAt = ?1 WHERE id = ?2",
        vec![turso::Value::Text(now), turso::Value::Text(id.clone())],
    )
    .await?;
    let data = data_text
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    Ok(Some(QueueJob { id, name, data }))
}

async fn run_job(state: &AppState, job: &QueueJob) -> ApiResult<()> {
    match job.name.as_str() {
        "AssetExtractMetadata" => {
            if let Some(id) = job.data.get("id").and_then(Value::as_str) {
                let _ = crate::routes_assets::apply_metadata_to_asset(state, id).await?;
            }
        }
        "AssetGenerateThumbnails" => {
            if let Some(id) = job.data.get("id").and_then(Value::as_str) {
                generate_thumbnail(state, id).await?;
            }
        }
        "LibraryScan" => {
            if let Some(id) = job.data.get("id").and_then(Value::as_str) {
                crate::routes_libraries::perform_scan(state, id).await?;
            }
        }
        "StorageTemplateMigrationSingle" => {
            if let Some(id) = job.data.get("id").and_then(Value::as_str) {
                storage_template_move(state, id).await?;
            }
        }
        "StorageTemplateMigration" => {
            let conn = state.db.connect().await?;
            let mut rows = conn
                .query("SELECT id FROM asset WHERE deletedAt IS NULL", ())
                .await?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next().await? {
                ids.push(crate::db::text(&row, 0)?);
            }
            drop(rows);
            for id in ids {
                let _ = storage_template_move(state, &id).await;
            }
        }
        "TagCleanup" => {
            let conn = state.db.connect().await?;
            conn.execute(
                "DELETE FROM tag WHERE NOT EXISTS (SELECT 1 FROM tag_asset ta WHERE ta.tagId = tag.id)",
                (),
            )
            .await?;
        }
        "PersonCleanup" => {
            let conn = state.db.connect().await?;
            conn.execute(
                "DELETE FROM person WHERE NOT EXISTS (SELECT 1 FROM asset_face af WHERE af.personGroupId = person.personGroupId)",
                (),
            )
            .await?;
        }
        "AssetUploadCleanupQueueAll" | "AssetUploadCleanup" => {
            cleanup_uploads(state).await?;
        }
        "SmartSearch" => {
            if let Some(id) = job.data.get("id").and_then(Value::as_str) {
                crate::ml::encode_clip_job(state, id).await?;
            }
        }
        "SmartSearchQueueAll" => {
            let force = job.data.get("force").and_then(Value::as_bool).unwrap_or(false);
            crate::ml::queue_smart_search_all(state, force).await?;
        }
        "AssetDetectFaces" => {
            if let Some(id) = job.data.get("id").and_then(Value::as_str) {
                crate::ml::detect_faces_job(state, id).await?;
            }
        }
        "AssetDetectFacesQueueAll" => {
            let force = job.data.get("force").and_then(Value::as_bool).unwrap_or(false);
            crate::ml::queue_detect_faces_all(state, force).await?;
        }
        "FacialRecognitionQueueAll" => {
            let force = job.data.get("force").and_then(Value::as_bool).unwrap_or(false);
            crate::ml::queue_facial_recognition_all(state, force).await?;
        }
        "FacialRecognition" => {
            if let Some(id) = job.data.get("id").and_then(Value::as_str) {
                let deferred = job.data.get("deferred").and_then(Value::as_bool).unwrap_or(false);
                crate::ml::recognize_face_job(state, id, deferred).await?;
            }
        }
        "PersonGenerateThumbnail" => {
            if let (Some(owner_id), Some(group_id)) = (
                job.data.get("ownerId").and_then(Value::as_str),
                job.data.get("personGroupId").and_then(Value::as_str),
            ) {
                crate::ml::generate_person_thumbnail(state, owner_id, group_id).await?;
            }
        }
        "AssetDetectDuplicates" => {
            if let Some(id) = job.data.get("id").and_then(Value::as_str) {
                crate::ml::duplicate_detection_job(state, id).await?;
            }
        }
        "DatabaseBackup" => {
            crate::routes_admin::backup_job(state).await?;
        }
        "VectorIndexRebuild" => {
            let kind = job.data.get("kind").and_then(Value::as_str).unwrap_or("all");
            if kind == "all" {
                for kind in crate::vector_index::KINDS {
                    crate::vector_index::rebuild(state, kind).await?;
                }
            } else {
                crate::vector_index::rebuild(state, kind).await?;
            }
        }
        "IntegrityUntrackedFilesQueueAll" => {
            let refresh_only = job.data.get("refreshOnly").and_then(Value::as_bool).unwrap_or(false);
            crate::integrity::scan_untracked(state, refresh_only).await?;
        }
        "IntegrityMissingFilesQueueAll" => {
            let refresh_only = job.data.get("refreshOnly").and_then(Value::as_bool).unwrap_or(false);
            crate::integrity::scan_missing(state, refresh_only).await?;
        }
        "IntegrityChecksumFiles" => {
            let refresh_only = job.data.get("refreshOnly").and_then(Value::as_bool).unwrap_or(false);
            crate::integrity::scan_checksums(state, refresh_only).await?;
        }
        "IntegrityUntrackedFilesRefresh" | "IntegrityUntrackedFiles" => {
            crate::integrity::scan_untracked(state, true).await?;
        }
        "IntegrityMissingFilesRefresh" | "IntegrityMissingFiles" => {
            crate::integrity::scan_missing(state, true).await?;
        }
        "IntegrityChecksumFilesRefresh" => {
            crate::integrity::scan_checksums(state, true).await?;
        }
        "IntegrityDeleteReportType" => {
            match job.data.get("type").and_then(Value::as_str) {
                Some(kind) => crate::integrity::delete_reports_by_type(state, kind).await?,
                None => {
                    for kind in crate::integrity::TYPES {
                        crate::integrity::delete_reports_by_type(state, kind).await?;
                    }
                }
            }
        }
        "AssetDetectDuplicatesQueueAll" => {
            let conn = state.db.connect().await?;
            let mut rows = conn
                .query(
                    "SELECT s.assetId FROM smart_search s JOIN asset a ON a.id = s.assetId LEFT JOIN asset_job_status js ON js.assetId = a.id WHERE a.deletedAt IS NULL AND (js.duplicatesDetectedAt IS NULL)",
                    (),
                )
                .await?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next().await? {
                ids.push(crate::db::text(&row, 0)?);
            }
            drop(rows);
            for id in ids {
                enqueue(state, "duplicateDetection", "AssetDetectDuplicates", json!({ "id": id })).await?;
            }
        }
        _ => {}
    }
    Ok(())
}

async fn generate_thumbnail(state: &AppState, asset_id: &str) -> ApiResult<()> {
    let Some(asset) = crate::routes_assets::get_asset_row(state, asset_id).await? else {
        return Ok(());
    };
    let conn = state.db.connect().await?;
    if let Some(_) = asset.thumbhash {
        return Ok(());
    }
    let original_path = crate::routes_assets::resolve_asset_path(state, &asset);
    let bytes = match tokio::fs::read(&original_path).await {
        Ok(bytes) => bytes,
        Err(_) => return Ok(()),
    };
    let now = crate::auth::now_iso();
    if let Some(thumbhash) = crate::thumbhash::hash_bytes(&bytes) {
        conn.execute(
            "UPDATE asset SET thumbhash = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4 AND thumbhash IS NULL",
            vec![
                turso::Value::Blob(thumbhash),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(asset_id.to_string()),
            ],
        )
        .await?;
    }
    conn.execute(
        "INSERT INTO asset_job_status (assetId, thumbnailsGeneratedAt) VALUES (?1, ?2) ON CONFLICT(assetId) DO UPDATE SET thumbnailsGeneratedAt = excluded.thumbnailsGeneratedAt",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(now),
        ],
    )
    .await?;
    Ok(())
}

pub async fn mark_metadata_extracted(state: &AppState, asset_id: &str) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO asset_job_status (assetId, metadataExtractedAt) VALUES (?1, ?2) ON CONFLICT(assetId) DO UPDATE SET metadataExtractedAt = excluded.metadataExtractedAt",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(crate::auth::now_iso()),
        ],
    )
    .await?;
    Ok(())
}

fn template_value(template: &str, values: &std::collections::HashMap<&str, String>) -> String {
    let mut result = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        result.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            result.push_str(&rest[start..]);
            return result;
        };
        let token = after[..end].trim();
        if let Some(value) = values.get(token) {
            result.push_str(value);
        }
        rest = &after[end + 2..];
    }
    result.push_str(rest);
    result
}

async fn storage_template_move(state: &AppState, asset_id: &str) -> ApiResult<()> {
    let config = crate::routes_config::current_config(state).await?;
    let enabled = config
        .pointer("/storageTemplate/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !enabled {
        return Ok(());
    }
    let template = config
        .pointer("/storageTemplate/template")
        .and_then(Value::as_str)
        .unwrap_or("{{y}}/{{y}}-{{MM}}-{{dd}}/{{filename}}")
        .to_string();
    let Some(asset) = crate::routes_assets::get_asset_row(state, asset_id).await? else {
        return Ok(());
    };
    let created = crate::auth::parse_iso(&asset.file_created_at);
    use chrono::{Datelike, Timelike};
    let current = crate::routes_assets::resolve_asset_path(state, &asset);
    if !current.exists() {
        return Ok(());
    }
    let path = current.as_path();
    let file_name = std::path::Path::new(&asset.original_file_name);
    let stem = file_name
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("unnamed")
        .to_string();
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    let hour = created.hour();
    let mut values = std::collections::HashMap::new();
    values.insert("y", created.format("%Y").to_string());
    values.insert("iy", created.format("%Y").to_string());
    values.insert("MM", created.format("%m").to_string());
    values.insert("m", created.month().to_string());
    values.insert("dd", created.format("%d").to_string());
    values.insert("d", created.day().to_string());
    values.insert("H", created.format("%H").to_string());
    values.insert(
        "h",
        format!("{:02}", if hour % 12 == 0 { 12 } else { hour % 12 }),
    );
    values.insert("mm", created.format("%M").to_string());
    values.insert("ss", created.format("%S").to_string());
    values.insert("s", created.second().to_string());
    values.insert("filename", stem);
    values.insert("ext", format!(".{ext}"));
    values.insert("extUpper", ext.to_ascii_uppercase());
    values.insert(
        "checksum",
        base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            &asset.checksum,
        ),
    );
    let rendered = template_value(&template, &values);
    let mut relative = std::path::PathBuf::from(rendered);
    if relative.extension().is_none() && !ext.is_empty() {
        relative.set_extension(ext);
    }
    let target = state.config.media_location.join(&relative);
    if current == target {
        return Ok(());
    }
    let logical_target = crate::media_path::logical_path(state, &target);
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| ApiError::Internal(format!("Unable to create folder: {error}")))?;
    }
    if tokio::fs::rename(&current, &target).await.is_err() {
        tokio::fs::copy(&current, &target)
            .await
            .map_err(|error| ApiError::Internal(format!("Unable to move file: {error}")))?;
        let _ = tokio::fs::remove_file(&current).await;
    }
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE asset SET originalPath = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
        vec![
            turso::Value::Text(logical_target),
            turso::Value::Text(crate::auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(asset.id),
        ],
    )
    .await?;
    Ok(())
}

async fn cleanup_uploads(state: &AppState) -> ApiResult<()> {
    let config = crate::routes_config::current_config(state).await?;
    let max_age = config
        .pointer("/upload/maxAge")
        .and_then(Value::as_i64)
        .unwrap_or(259_200);
    let cutoff = chrono::Utc::now() - chrono::Duration::seconds(max_age);
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, ownerId, path, size, sidecarPath, createdAt FROM asset_upload",
            (),
        )
        .await?;
    let mut stale = Vec::new();
    while let Some(row) = rows.next().await? {
        let created_at = crate::db::text(&row, 5)?;
        if crate::auth::parse_iso(&created_at) < cutoff {
            stale.push((
                crate::db::text(&row, 0)?,
                crate::db::text(&row, 1)?,
                crate::db::text(&row, 2)?,
                crate::db::integer(&row, 3)?,
                crate::db::opt_text(&row, 4)?,
            ));
        }
    }
    drop(rows);
    for (id, owner_id, path, size, sidecar) in stale {
        let conn = state.db.connect().await?;
        conn.execute(
            "DELETE FROM asset_upload WHERE id = ?1",
            vec![turso::Value::Text(id)],
        )
        .await?;
        let _ = tokio::fs::remove_file(crate::media_path::resolve_path(state, &path)).await;
        if let Some(sidecar) = sidecar {
            let _ = tokio::fs::remove_file(crate::media_path::resolve_path(state, &sidecar)).await;
        }
        conn.execute(
            "UPDATE user SET quotaUsageInBytes = MAX(0, quotaUsageInBytes - ?1) WHERE id = ?2",
            vec![turso::Value::Integer(size), turso::Value::Text(owner_id)],
        )
        .await?;
    }
    Ok(())
}
