use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::db::text;
use crate::error::{ApiError, ApiResult};
use crate::extract::ApiJson;
use crate::state::AppState;

pub async fn empty_trash(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.delete")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, originalPath, libraryId, livePhotoVideoId, ownerId FROM asset WHERE ownerId = ?1 AND deletedAt IS NOT NULL AND status = 'trashed' AND isOffline = 0",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut records = Vec::new();
    while let Some(row) = rows.next().await? {
        records.push((
            text(&row, 0)?,
            text(&row, 1)?,
            crate::db::opt_text(&row, 2)?,
            crate::db::opt_text(&row, 3)?,
            text(&row, 4)?,
        ));
    }
    drop(rows);
    let mut ids = Vec::new();
    for (id, original_path, library_id, live_photo_video_id, owner_id) in records {
        let conn = state.db.connect().await?;
        let mut size_rows = conn
            .query(
                "SELECT fileSizeInByte FROM asset_exif WHERE assetId = ?1",
                vec![turso::Value::Text(id.clone())],
            )
            .await?;
        let file_size = match size_rows.next().await? {
            Some(row) => crate::db::opt_integer(&row, 0)?.unwrap_or(0),
            None => 0,
        };
        drop(size_rows);
        conn.execute(
            "DELETE FROM asset WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
        let _ = tokio::fs::remove_file(crate::media_path::resolve_path(&state, &original_path)).await;
        if library_id.is_none() && file_size > 0 {
            conn.execute(
                "UPDATE user SET quotaUsageInBytes = MAX(0, quotaUsageInBytes - ?1), updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                vec![
                    turso::Value::Integer(file_size),
                    turso::Value::Text(auth::now_iso()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(owner_id),
                ],
            )
            .await?;
        }
        if let Some(motion_id) = live_photo_video_id {
            let mut refs = conn
                .query(
                    "SELECT COUNT(*) FROM asset WHERE livePhotoVideoId = ?1",
                    vec![turso::Value::Text(motion_id.clone())],
                )
                .await?;
            let remaining = match refs.next().await? {
                Some(row) => crate::db::integer(&row, 0)?,
                None => 0,
            };
            drop(refs);
            if remaining == 0 {
                if let Some(motion) =
                    crate::routes_assets::get_asset_row(&state, &motion_id).await?
                {
                    let conn = state.db.connect().await?;
                    conn.execute(
                        "DELETE FROM asset WHERE id = ?1",
                        vec![turso::Value::Text(motion_id.clone())],
                    )
                    .await?;
                    let _ = tokio::fs::remove_file(crate::routes_assets::resolve_asset_path(&state, &motion)).await;
                }
                state
                    .realtime
                    .publish("on_asset_delete", Value::String(motion_id));
            }
        }
        ids.push(id);
    }
    for id in &ids {
        state
            .realtime
            .publish("on_asset_delete", Value::String(id.clone()));
    }
    Ok(Json(json!({ "count": ids.len() })))
}

pub async fn restore_trash(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.delete")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT COUNT(*) FROM asset WHERE ownerId = ?1 AND status = 'trashed' AND isOffline = 0",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let count = match rows.next().await? {
        Some(row) => crate::db::integer(&row, 0)?,
        None => 0,
    };
    drop(rows);
    conn.execute(
        "UPDATE asset SET status = 'active', deletedAt = NULL, updatedAt = ?1, updateId = ?2 WHERE ownerId = ?3 AND status = 'trashed' AND isOffline = 0",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;
    Ok(Json(json!({ "count": count })))
}

pub async fn restore_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.delete")?;
    let ids: Vec<String> = body
        .get("ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return Ok(Json(json!({ "count": 0 })));
    }
    let conn = state.db.connect().await?;
    let mut count = 0i64;
    for id in &ids {
        let affected = conn
            .execute(
                "UPDATE asset SET status = 'active', deletedAt = NULL, updatedAt = ?1, updateId = ?2 WHERE id = ?3 AND ownerId = ?4 AND status = 'trashed' AND isOffline = 0",
                vec![
                    turso::Value::Text(auth::now_iso()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(id.clone()),
                    turso::Value::Text(auth.user.id.clone()),
                ],
            )
            .await
            .map_err(ApiError::from)?;
        if affected > 0 {
            count += 1;
        }
    }
    Ok(Json(json!({ "count": count })))
}

#[allow(dead_code)]
fn _unused() -> ApiError {
    ApiError::BadRequest(String::new())
}
