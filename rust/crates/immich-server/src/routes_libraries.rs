use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::auth::{self, CurrentAuth};
use crate::db::{opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

fn json_string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_stored_array(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn library_json(row: &turso::Row) -> ApiResult<Value> {
    let id = text(row, 0)?;
    let import_paths = parse_stored_array(&text(row, 5)?);
    let exclusion_patterns = parse_stored_array(&text(row, 6)?);
    Ok(json!({
        "id": id.clone(),
        "ownerId": text(row, 1)?,
        "name": text(row, 2)?,
        "createdAt": text(row, 3)?,
        "updatedAt": text(row, 4)?,
        "refreshedAt": opt_text(row, 7)?,
        "assetCount": crate::db::integer(row, 8)?,
        "importPaths": import_paths,
        "exclusionPatterns": exclusion_patterns,
    }))
}

const LIBRARY_SELECT: &str = "SELECT l.id, l.ownerId, l.name, l.createdAt, l.updatedAt, l.importPaths, l.exclusionPatterns, l.refreshedAt, (SELECT COUNT(*) FROM asset a WHERE a.libraryId = l.id AND a.deletedAt IS NULL) FROM library l";

pub async fn list_libraries(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("library.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(&format!("{LIBRARY_SELECT} ORDER BY l.createdAt"), ())
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(library_json(&row)?);
    }
    Ok(Json(Value::Array(out)))
}

pub async fn create_library(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_admin()?;
    auth.require_permission("library.create")?;
    let owner_id = body
        .get("ownerId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?
        .to_string();
    if auth::get_user_by_id(&state, &owner_id, false)
        .await?
        .is_none()
    {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    let import_paths = json_string_array(body.get("importPaths"));
    let exclusion_patterns = json_string_array(body.get("exclusionPatterns"));
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            import_paths
                .first()
                .cloned()
                .unwrap_or_else(|| "External Library".to_string())
        });
    let id = uuid::Uuid::new_v4().to_string();
    let now = auth::now_iso();
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO library (id, ownerId, name, createdAt, updatedAt, refreshedAt, importPaths, exclusionPatterns, updateId) VALUES (?1, ?2, ?3, ?4, ?4, NULL, ?5, ?6, ?7)",
        vec![
            turso::Value::Text(id.clone()),
            turso::Value::Text(owner_id),
            turso::Value::Text(name),
            turso::Value::Text(now),
            turso::Value::Text(json!(import_paths).to_string()),
            turso::Value::Text(json!(exclusion_patterns).to_string()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    let mut rows = conn
        .query(
            &format!("{LIBRARY_SELECT} WHERE l.id = ?1"),
            vec![turso::Value::Text(id)],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::Internal("Library not found".to_string()))?;
    Ok((StatusCode::CREATED, Json(library_json(&row)?)))
}

pub async fn get_library(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("library.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            &format!("{LIBRARY_SELECT} WHERE l.id = ?1"),
            vec![turso::Value::Text(id)],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Library not found".to_string()));
    };
    Ok(Json(library_json(&row)?))
}

pub async fn update_library(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("library.update")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT name, importPaths, exclusionPatterns FROM library WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Library not found".to_string()));
    };
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| text(&row, 0).unwrap_or_default());
    let import_paths = match body.get("importPaths") {
        Some(value) => json_string_array(Some(value)),
        None => parse_stored_array(&text(&row, 1)?),
    };
    let exclusion_patterns = match body.get("exclusionPatterns") {
        Some(value) => json_string_array(Some(value)),
        None => parse_stored_array(&text(&row, 2)?),
    };
    drop(rows);
    conn.execute(
        "UPDATE library SET name = ?1, importPaths = ?2, exclusionPatterns = ?3, updatedAt = ?4, updateId = ?5 WHERE id = ?6",
        vec![
            turso::Value::Text(name),
            turso::Value::Text(json!(import_paths).to_string()),
            turso::Value::Text(json!(exclusion_patterns).to_string()),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    let mut rows = conn
        .query(
            &format!("{LIBRARY_SELECT} WHERE l.id = ?1"),
            vec![turso::Value::Text(id)],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::BadRequest("Library not found".to_string()))?;
    Ok(Json(library_json(&row)?))
}

pub async fn delete_library(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_admin()?;
    auth.require_permission("library.delete")?;
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE asset SET deletedAt = COALESCE(deletedAt, ?1), updatedAt = ?1, updateId = ?2 WHERE libraryId = ?3",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    conn.execute(
        "DELETE FROM library WHERE id = ?1",
        vec![turso::Value::Text(id)],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn for_scan(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_admin()?;
    auth.require_permission("library.update")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT 1 FROM library WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    if rows.next().await?.is_none() {
        return Err(ApiError::BadRequest("Library not found".to_string()));
    }
    drop(rows);
    crate::jobs::enqueue(&state, "library", "LibraryScan", json!({ "id": id })).await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn scan_library(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("library.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            &format!("{LIBRARY_SELECT} WHERE l.id = ?1"),
            vec![turso::Value::Text(id)],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Library not found".to_string()));
    };
    let mut import_paths = parse_stored_array(&text(&row, 5)?);
    if let Some(value) = body.get("importPaths") {
        import_paths = json_string_array(Some(value));
    }
    let mut results = Vec::new();
    for path in import_paths {
        results.push(json!({
            "importPath": path,
            "isValid": Path::new(&path).exists(),
        }));
    }
    Ok(Json(json!({ "importPaths": results })))
}

pub async fn library_statistics(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("library.statistics")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT a.type, COALESCE(e.fileSizeInByte, 0) FROM asset a LEFT JOIN asset_exif e ON e.assetId = a.id WHERE a.libraryId = ?1 AND a.deletedAt IS NULL",
            vec![turso::Value::Text(id)],
        )
        .await?;
    let mut photos = 0i64;
    let mut videos = 0i64;
    let mut usage = 0i64;
    while let Some(row) = rows.next().await? {
        let asset_type = text(&row, 0)?;
        if asset_type == "VIDEO" {
            videos += 1;
        } else {
            photos += 1;
        }
        usage += crate::db::integer(&row, 1)?;
    }
    Ok(Json(json!({
        "photos": photos,
        "videos": videos,
        "total": photos + videos,
        "usage": usage,
    })))
}

fn glob_match(pattern: &[char], text: &[char]) -> bool {
    if pattern.is_empty() {
        return text.is_empty();
    }
    let current = pattern[0];
    if current == '*' {
        let double = pattern.get(1) == Some(&'*');
        if double {
            if glob_match(&pattern[2..], text) {
                return true;
            }
            if !text.is_empty() && glob_match(pattern, &text[1..]) {
                return true;
            }
            return false;
        }
        if glob_match(&pattern[1..], text) {
            return true;
        }
        if !text.is_empty() && text[0] != '/' && glob_match(pattern, &text[1..]) {
            return true;
        }
        return false;
    }
    if text.is_empty() {
        return false;
    }
    if current == '?' || current == text[0] {
        return glob_match(&pattern[1..], &text[1..]);
    }
    false
}


fn collect_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, files);
        } else if path.is_file() {
            files.push(path);
        }
    }
}

fn mtime_iso(metadata: &std::fs::Metadata) -> String {
    let millis = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| {
            duration
                .as_secs()
                .saturating_mul(1000)
                .saturating_add(u64::from((duration.subsec_nanos() + 500_000) / 1_000_000))
        })
        .and_then(|millis| i64::try_from(millis).ok());
    let modified = millis
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .unwrap_or_else(Utc::now);
    modified.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub async fn perform_scan(state: &AppState, library_id: &str) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT ownerId, importPaths, exclusionPatterns FROM library WHERE id = ?1",
            vec![turso::Value::Text(library_id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(());
    };
    let owner_id = text(&row, 0)?;
    let import_paths = parse_stored_array(&text(&row, 1)?);
    let exclusion_patterns = parse_stored_array(&text(&row, 2)?);
    drop(rows);

    let test_root = state.config.test_asset_dir.as_ref();
    let to_stored = |path: &Path| -> String {
        if let Some(root) = test_root {
            if let Ok(relative) = path.strip_prefix(root) {
                return format!("/test-assets/{}", relative.to_string_lossy());
            }
        }
        path.to_string_lossy().to_string()
    };
    let resolve_path = |path: &str| -> PathBuf {
        if let Some(root) = test_root {
            if path == "/test-assets" {
                return root.clone();
            }
            if let Some(rest) = path.strip_prefix("/test-assets/") {
                return root.join(rest);
            }
        }
        PathBuf::from(path)
    };
    let mut files = Vec::new();
    for path in &import_paths {
        let resolved = resolve_path(path);
        collect_files(&resolved, &mut files);
    }
    files.sort();
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    for file in files {
        let stored = to_stored(&file);
        let Some(file_name) = file.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if !crate::routes_assets::is_supported_media(file_name) {
            continue;
        }
        let stored_chars: Vec<char> = stored.chars().collect();
        let file_chars: Vec<char> = file.to_string_lossy().chars().collect();
        let is_excluded = exclusion_patterns.iter().any(|pattern| {
            let pattern_chars: Vec<char> = pattern.chars().collect();
            glob_match(&pattern_chars, &stored_chars) || glob_match(&pattern_chars, &file_chars)
        });
        if is_excluded {
            continue;
        }
        candidates.push((stored, file));
    }

    let conn = state.db.connect().await?;
    let mut existing_rows = conn
        .query(
            "SELECT id, originalPath, fileModifiedAt FROM asset WHERE libraryId = ?1 AND isExternal = 1",
            vec![turso::Value::Text(library_id.to_string())],
        )
        .await?;
    let mut existing: HashMap<String, (String, String)> = HashMap::new();
    while let Some(row) = existing_rows.next().await? {
        existing.insert(text(&row, 1)?, (text(&row, 0)?, text(&row, 2)?));
    }
    drop(existing_rows);

    let mut seen = std::collections::HashSet::new();
    for (stored_path, file) in candidates {
        let Some(file_name) = file.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(metadata) = tokio::fs::metadata(&file).await else {
            continue;
        };
        let modified = mtime_iso(&metadata);
        if let Some((asset_id, stored_modified)) = existing.get(&stored_path) {
            seen.insert(stored_path.clone());
            let conn = state.db.connect().await?;
            if stored_modified == &modified {
                conn.execute(
                    "UPDATE asset SET isOffline = 0, deletedAt = CASE WHEN status = 'trashed' THEN deletedAt ELSE NULL END WHERE id = ?1",
                    vec![turso::Value::Text(asset_id.clone())],
                )
                .await?;
                continue;
            }
            let Ok(bytes) = tokio::fs::read(&file).await else {
                continue;
            };
            let checksum = Sha1::digest(&bytes).to_vec();
            let now = auth::now_iso();
            conn.execute(
                "UPDATE asset SET checksum = ?1, fileModifiedAt = ?2, isOffline = 0, deletedAt = CASE WHEN status = 'trashed' THEN deletedAt ELSE NULL END, updatedAt = ?3, updateId = ?4 WHERE id = ?5",
                vec![
                    turso::Value::Blob(checksum),
                    turso::Value::Text(modified.clone()),
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(asset_id.clone()),
                ],
            )
            .await?;
            let _ = crate::routes_assets::apply_metadata_to_asset(state, asset_id).await?;
            if let Some(thumbhash) = crate::thumbhash::hash_bytes(&bytes) {
                conn.execute(
                    "UPDATE asset SET thumbhash = ?1 WHERE id = ?2",
                    vec![
                        turso::Value::Blob(thumbhash),
                        turso::Value::Text(asset_id.clone()),
                    ],
                )
                .await?;
            }
            continue;
        }
        seen.insert(stored_path.clone());
        let Ok(bytes) = tokio::fs::read(&file).await else {
            continue;
        };
        let checksum = Sha1::digest(&bytes).to_vec();
        let asset_id = uuid::Uuid::new_v4().to_string();
        let now = auth::now_iso();
        let asset_type = crate::routes_assets::asset_type_for(file_name);
        let conn = state.db.connect().await?;
        conn.execute(
            "INSERT INTO asset (id, ownerId, type, originalPath, fileCreatedAt, fileModifiedAt, isFavorite, duration, checksum, checksumAlgorithm, livePhotoVideoId, updatedAt, createdAt, originalFileName, thumbhash, isOffline, libraryId, isExternal, deletedAt, localDateTime, stackId, duplicateId, status, updateId, visibility, width, height, isEdited) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 0, NULL, ?6, 'sha1', NULL, ?7, ?7, ?8, NULL, 0, ?9, 1, NULL, ?5, NULL, NULL, 'active', ?10, 'timeline', NULL, NULL, 0)",
            vec![
                turso::Value::Text(asset_id.clone()),
                turso::Value::Text(owner_id.clone()),
                turso::Value::Text(asset_type.to_string()),
                turso::Value::Text(stored_path.clone()),
                turso::Value::Text(modified.clone()),
                turso::Value::Blob(checksum),
                turso::Value::Text(now.clone()),
                turso::Value::Text(file_name.to_string()),
                turso::Value::Text(library_id.to_string()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
        if let Some(thumbhash) = crate::thumbhash::hash_bytes(&bytes) {
            conn.execute(
                "UPDATE asset SET thumbhash = ?1 WHERE id = ?2",
                vec![
                    turso::Value::Blob(thumbhash),
                    turso::Value::Text(asset_id.clone()),
                ],
            )
            .await?;
        }
        crate::text_index::refresh_asset(&conn, &asset_id).await?;
        let _ = crate::routes_assets::apply_metadata_to_asset(state, &asset_id).await?;
    }
    for (path, (asset_id, _)) in existing {
        if !seen.contains(&path) {
            let conn = state.db.connect().await?;
            conn.execute(
                "UPDATE asset SET isOffline = 1, deletedAt = COALESCE(deletedAt, ?1), updatedAt = ?1, updateId = ?2 WHERE id = ?3",
                vec![
                    turso::Value::Text(auth::now_iso()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(asset_id),
                ],
            )
            .await?;
        }
    }
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE library SET refreshedAt = ?1, updatedAt = ?1 WHERE id = ?2",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(library_id.to_string()),
        ],
    )
    .await?;
    Ok(())
}
