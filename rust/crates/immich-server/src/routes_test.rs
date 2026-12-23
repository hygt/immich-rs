use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;

use crate::error::{ApiError, ApiResult};
use crate::extract::ApiJson;
use crate::state::AppState;

const DELETE_ORDER: &[&str] = &[
    "asset_job_status",
    "face_search",
    "smart_search",
    "vector_index_state",
    "job_queue",
    "job_queue_state",
    "asset_upload",
    "asset_file",
    "asset_exif",
    "asset_face",
    "asset_metadata",
    "asset",
    "album_asset",
    "album_user",
    "album",
    "activity",
    "stack",
    "library",
    "shared_link_asset",
    "shared_link",
    "person",
    "person_group",
    "tag_asset",
    "tag",
    "tag_closure",
    "stack",
    "partner",
    "api_key",
    "session_sync_checkpoint",
    "session",
    "user_metadata",
    "user",
    "cluster_group",
    "integrity_report",
];

pub async fn reset_database(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<serde_json::Value>,
) -> ApiResult<impl IntoResponse> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let conn = state.db.connect().await?;
    let requested: Option<Vec<String>> =
        body.get("tables")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .map(ToString::to_string)
                    .collect()
            });
    let full_reset = requested.is_none();
    let requested_set: Vec<String> = requested.unwrap_or_default();
    let reset_system_metadata =
        full_reset || requested_set.iter().any(|table| table == "system_metadata");

    let mut rows = conn
        .query("SELECT name FROM sqlite_master WHERE type = 'table'", ())
        .await?;
    let mut existing = Vec::new();
    while let Some(row) = rows.next().await? {
        existing.push(crate::db::text(&row, 0)?);
    }

    for table in DELETE_ORDER {
        let selected = full_reset
            || requested_set.iter().any(|item| item == table)
            || (requested_set.iter().any(|item| item == "user")
                && matches!(
                    *table,
                    "asset_file"
                        | "asset_exif"
                        | "asset_face"
                        | "asset"
                        | "api_key"
                        | "session"
                        | "user_metadata"
                        | "user"
                ));
        if selected && existing.iter().any(|name| name == table) {
            conn.execute(format!("DELETE FROM {table}"), ()).await?;
        }
    }
    if reset_system_metadata {
        conn.execute(
            "DELETE FROM system_metadata WHERE key NOT IN ('reverse-geocoding-state', 'system-flags')",
            (),
        )
        .await?;
    }
    if full_reset
        || requested_set
            .iter()
            .any(|table| matches!(table.as_str(), "smart_search" | "face_search" | "vector_index_state"))
    {
        crate::vector_index::reset_all(&state).await?;
    }
    if full_reset {
        for folder in ["upload", "library", "encoded-video", "thumbs", "profile"] {
            let _ = std::fs::remove_dir_all(state.config.media_location.join(folder));
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn asset_keyframes(
    State(state): State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> ApiResult<axum::Json<serde_json::Value>> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT pts, accDuration, ownDuration, totalDuration, packetCount, outputFrames FROM asset_keyframe WHERE assetId = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::NotFound("Not found".to_string()));
    };
    let value = serde_json::json!({
        "assetId": id,
        "pts": serde_json::from_str::<serde_json::Value>(&crate::db::text(&row, 0)?).unwrap_or_default(),
        "accDuration": serde_json::from_str::<serde_json::Value>(&crate::db::text(&row, 1)?).unwrap_or_default(),
        "ownDuration": serde_json::from_str::<serde_json::Value>(&crate::db::text(&row, 2)?).unwrap_or_default(),
        "totalDuration": crate::db::integer(&row, 3)?,
        "packetCount": crate::db::integer(&row, 4)?,
        "outputFrames": crate::db::integer(&row, 5)?,
    });
    Ok(axum::Json(value))
}

pub async fn geodata_stats(State(state): State<AppState>) -> ApiResult<axum::Json<serde_json::Value>> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    Ok(axum::Json(crate::geodata::stats()))
}

pub async fn geodata_search(
    State(state): State<AppState>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> ApiResult<axum::Json<serde_json::Value>> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let query = raw.unwrap_or_default();
    let name = crate::auth::query_param(&query, "name").unwrap_or_default();
    let start = std::time::Instant::now();
    let places = crate::geodata::search_places(&name);
    Ok(axum::Json(serde_json::json!({
        "count": places.len(),
        "ms": start.elapsed().as_secs_f64() * 1000.0,
        "first": places.first(),
    })))
}

pub async fn vector_index_parity(
    State(state): State<AppState>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> ApiResult<axum::Json<serde_json::Value>> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let query = raw.unwrap_or_default();
    let kind = crate::auth::query_param(&query, "kind").unwrap_or_else(|| "smart_search".to_string());
    let queries = crate::auth::query_param(&query, "queries")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(10);
    let k = crate::auth::query_param(&query, "k")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(10);
    Ok(axum::Json(
        crate::vector_index::parity_check(&state, &kind, queries, k).await?,
    ))
}

pub async fn vector_index_bench(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<serde_json::Value>,
) -> ApiResult<axum::Json<serde_json::Value>> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let kind = body
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("smart_search");
    let count = body.get("count").and_then(serde_json::Value::as_u64).unwrap_or(10000) as usize;
    let dim = body.get("dim").and_then(serde_json::Value::as_u64).unwrap_or(128) as usize;
    let queries = body.get("queries").and_then(serde_json::Value::as_u64).unwrap_or(20) as usize;
    let k = body.get("k").and_then(serde_json::Value::as_u64).unwrap_or(10) as usize;
    Ok(axum::Json(crate::vector_index::synthetic_bench(
        kind, count, dim, queries, k,
    )))
}

pub async fn vector_index_seed(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<serde_json::Value>,
) -> ApiResult<StatusCode> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let count = body.get("count").and_then(serde_json::Value::as_u64).unwrap_or(100) as usize;
    let dim = body.get("dim").and_then(serde_json::Value::as_u64).unwrap_or(32) as usize;
    let k = body.get("k").and_then(serde_json::Value::as_u64).unwrap_or(10) as usize;
    let conn = state.db.connect().await?;
    let mut user_rows = conn
        .query("SELECT id FROM user ORDER BY createdAt ASC LIMIT 1", ())
        .await?;
    let owner_id = match user_rows.next().await? {
        Some(row) => crate::db::text(&row, 0)?,
        None => return Err(ApiError::BadRequest("No user exists".to_string())),
    };
    drop(user_rows);
    let mut seed = 0x123456789ABCDEF0u64 ^ (count as u64) ^ ((dim as u64) << 32);
    let mut vectors = Vec::with_capacity(count);
    for _ in 0..count {
        let mut vector = Vec::with_capacity(dim);
        for _ in 0..dim {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            vector.push(((seed >> 40) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0);
        }
        vectors.push(vector);
    }
    let now = crate::auth::now_iso();
    for (index, vector) in vectors.iter().enumerate() {
        let id = format!("00000000-0000-4000-8000-{:012}", index + 1);
        let checksum = format!("seed-{index}").into_bytes();
        conn.execute(
            "INSERT OR REPLACE INTO asset (id, ownerId, type, originalPath, fileCreatedAt, fileModifiedAt, checksum, updatedAt, createdAt, originalFileName, localDateTime, status, updateId, visibility) VALUES (?1, ?2, 'IMAGE', ?3, ?4, ?4, ?5, ?4, ?4, ?6, ?4, 'active', ?7, 'timeline')",
            vec![
                turso::Value::Text(id.clone()),
                turso::Value::Text(owner_id.clone()),
                turso::Value::Text(format!("/data/upload/seed_{index}.jpg")),
                turso::Value::Text(now.clone()),
                turso::Value::Blob(checksum),
                turso::Value::Text(format!("seed_{index}.jpg")),
                turso::Value::Text(format!("seed-update-{index}")),
            ],
        )
        .await?;
        conn.execute(
            "INSERT OR REPLACE INTO smart_search (assetId, embedding) VALUES (?1, ?2)",
            vec![
                turso::Value::Text(id),
                turso::Value::Blob(crate::ml::embedding_to_blob(vector)),
            ],
        )
        .await?;
    }
    crate::vector_index::reset_state(&conn, "smart_search", count as i64).await?;
    drop(conn);
    crate::vector_index::invalidate(&state, "smart_search").await?;
    crate::vector_index::rebuild(&state, "smart_search").await?;
    let result = crate::vector_index::parity_check(&state, "smart_search", 20, k.max(1)).await?;
    tracing::info!("seeded vector index benchmark: {result}");
    Ok(StatusCode::CREATED)
}

pub async fn scale_seed(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<serde_json::Value>,
) -> ApiResult<axum::Json<serde_json::Value>> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let count = body.get("count").and_then(serde_json::Value::as_u64).unwrap_or(1000) as usize;
    let conn = state.db.connect().await?;
    let mut owner_rows = conn
        .query("SELECT id FROM user ORDER BY createdAt ASC LIMIT 1", ())
        .await?;
    let owner_id = match owner_rows.next().await? {
        Some(row) => crate::db::text(&row, 0)?,
        None => return Err(ApiError::BadRequest("No user exists".to_string())),
    };
    drop(owner_rows);
    let mut count_rows = conn.query("SELECT COUNT(*) FROM asset", ()).await?;
    let start = match count_rows.next().await? {
        Some(row) => crate::db::integer(&row, 0)? as usize,
        None => 0,
    };
    drop(count_rows);
    let started = std::time::Instant::now();
    conn.execute_batch("BEGIN IMMEDIATE").await?;
    let result: ApiResult<()> = async {
        let now = crate::auth::now_iso();
        for index in 0..count {
            let ordinal = start + index;
            let id = format!("00000000-0000-4000-8000-{:012}", ordinal + 1);
            let mut checksum = vec![0u8; 20];
            let bytes = (ordinal as u64).to_be_bytes();
            checksum[12..20].copy_from_slice(&bytes);
            conn.execute(
                "INSERT OR REPLACE INTO asset (id, ownerId, type, originalPath, fileCreatedAt, fileModifiedAt, checksum, updatedAt, createdAt, originalFileName, localDateTime, status, updateId, visibility) VALUES (?1, ?2, 'IMAGE', ?3, ?4, ?4, ?5, ?4, ?4, ?6, ?4, 'active', ?7, 'timeline')",
                vec![
                    turso::Value::Text(id.clone()),
                    turso::Value::Text(owner_id.clone()),
                    turso::Value::Text(format!("/data/upload/scale_{ordinal}.jpg")),
                    turso::Value::Text(now.clone()),
                    turso::Value::Blob(checksum),
                    turso::Value::Text(format!("scale_{ordinal}.jpg")),
                    turso::Value::Text(format!("10000000-0000-4000-8000-{:012}", ordinal + 1)),
                ],
            )
            .await?;
            conn.execute(
                "INSERT OR REPLACE INTO asset_exif (assetId, make, model, exifImageWidth, exifImageHeight, fileSizeInByte, city, state, country, updatedAt, updateId) VALUES (?1, 'ScaleCam', 'Model', 100, 80, 1024, 'ScaleCity', 'ScaleState', 'ScaleCountry', ?2, ?3)",
                vec![
                    turso::Value::Text(id),
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(format!("20000000-0000-4000-8000-{:012}", ordinal + 1)),
                ],
            )
            .await?;
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT").await?;
        }
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK").await;
            return Err(error);
        }
    }
    Ok(axum::Json(serde_json::json!({
        "seeded": count,
        "totalAssets": start + count,
        "elapsedMs": started.elapsed().as_secs_f64() * 1000.0,
    })))
}

pub async fn text_index_stats(State(state): State<AppState>) -> ApiResult<axum::Json<serde_json::Value>> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    Ok(axum::Json(crate::text_index::stats(&state).await?))
}

pub async fn text_index_rebuild(State(state): State<AppState>) -> ApiResult<axum::Json<serde_json::Value>> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    crate::text_index::ensure_indexed(&state).await?;
    Ok(axum::Json(crate::text_index::stats(&state).await?))
}

pub fn test_router() -> Router<AppState> {
    Router::new()
        .route("/__test/reset-database", post(reset_database))
        .route("/__test/faces", post(crate::routes_social::test_create_face))
        .route(
            "/__test/people/{id}/thumbnail",
            post(crate::routes_social::test_set_person_thumbnail),
        )
        .route("/__test/vector-index/parity", axum::routing::get(vector_index_parity))
        .route("/__test/vector-index/bench", post(vector_index_bench))
        .route("/__test/vector-index/seed", post(vector_index_seed))
        .route("/__test/geodata/stats", axum::routing::get(geodata_stats))
        .route("/__test/assets/{id}/keyframes", axum::routing::get(asset_keyframes))
        .route("/__test/geodata/search", axum::routing::get(geodata_search))
        .route("/__test/text-index/stats", axum::routing::get(text_index_stats))
        .route("/__test/text-index/rebuild", post(text_index_rebuild))
        .route("/__test/scale/seed", post(scale_seed))
}
