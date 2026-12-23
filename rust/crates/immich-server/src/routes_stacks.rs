use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::db::text;
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

async fn stack_asset_ids(state: &AppState, stack_id: &str) -> ApiResult<Vec<String>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id FROM asset WHERE stackId = ?1 AND deletedAt IS NULL ORDER BY createdAt",
            vec![turso::Value::Text(stack_id.to_string())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(text(&row, 0)?);
    }
    Ok(out)
}

async fn stack_json(state: &AppState, stack_id: &str, auth: &CurrentAuth) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, primaryAssetId FROM stack WHERE id = ?1",
            vec![turso::Value::Text(stack_id.to_string())],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::BadRequest("Asset stack not found".to_string()))?;
    let primary = text(&row, 1)?;
    let asset_ids = stack_asset_ids(state, stack_id).await?;
    let mut assets = Vec::new();
    let mut ordered = Vec::new();
    if asset_ids.iter().any(|id| id == &primary) {
        ordered.push(primary.clone());
    }
    for id in &asset_ids {
        if id != &primary {
            ordered.push(id.clone());
        }
    }
    for id in ordered {
        if let Some(asset) = crate::routes_assets::get_asset_row(state, &id).await? {
            assets.push(crate::routes_assets::asset_json(state, &asset, Some(auth)).await?);
        }
    }
    Ok(json!({
        "id": stack_id,
        "primaryAssetId": primary,
        "assets": assets
    }))
}

pub async fn list_stacks(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("stack.read")?;
    let query = raw.unwrap_or_default();
    let primary_filter = auth::query_param(&query, "primaryAssetId");
    let conn = state.db.connect().await?;
    let mut rows = if let Some(primary) = primary_filter {
        conn.query(
            "SELECT id FROM stack WHERE ownerId = ?1 AND primaryAssetId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(primary),
            ],
        )
        .await?
    } else {
        conn.query(
            "SELECT id FROM stack WHERE ownerId = ?1 ORDER BY createdAt",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?
    };
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(text(&row, 0)?);
    }
    let mut out = Vec::new();
    for id in ids {
        out.push(stack_json(&state, &id, &auth).await?);
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_stack(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("stack.read")?;
    Ok(Json(stack_json(&state, &id, &auth).await?))
}

pub async fn create_stack(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("asset.update")?;
    let asset_ids: Vec<String> = body
        .get("assetIds")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    if asset_ids.len() < 2 {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    let mut existing_stack: Option<String> = None;
    for asset_id in &asset_ids {
        let Some(asset) = crate::routes_assets::get_asset_row(&state, asset_id).await? else {
            return Err(ApiError::BadRequest(
                "Not found or no asset.update access".to_string(),
            ));
        };
        if asset.owner_id != auth.user.id {
            return Err(ApiError::BadRequest(
                "Not found or no asset.update access".to_string(),
            ));
        }
        if existing_stack.is_none() {
            existing_stack = asset.stack_id.clone();
        }
    }
    let conn = state.db.connect().await?;
    let now = auth::now_iso();
    let had_existing_stack = existing_stack.is_some();
    let stack_id = if let Some(stack_id) = existing_stack {
        stack_id
    } else {
        let stack_id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO stack (id, createdAt, updatedAt, updateId, primaryAssetId, ownerId) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            vec![
                turso::Value::Text(stack_id.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(asset_ids[0].clone()),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
        stack_id
    };
    if had_existing_stack {
        conn.execute(
            "UPDATE stack SET primaryAssetId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
            vec![
                turso::Value::Text(asset_ids[0].clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(stack_id.clone()),
            ],
        )
        .await?;
    }
    for asset_id in &asset_ids {
        conn.execute(
            "UPDATE asset SET stackId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
            vec![
                turso::Value::Text(stack_id.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(asset_id.clone()),
            ],
        )
        .await?;
    }
    Ok((
        StatusCode::CREATED,
        Json(stack_json(&state, &stack_id, &auth).await?),
    ))
}

pub async fn update_stack(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("stack.update")?;
    let conn = state.db.connect().await?;
    if let Some(primary) = body.get("primaryAssetId").and_then(Value::as_str) {
        let mut rows = conn
            .query(
                "SELECT 1 FROM asset WHERE id = ?1 AND stackId = ?2",
                vec![
                    turso::Value::Text(primary.to_string()),
                    turso::Value::Text(id.clone()),
                ],
            )
            .await?;
        if rows.next().await?.is_none() {
            return Err(ApiError::BadRequest(
                "Primary asset must be in the stack".to_string(),
            ));
        }
        conn.execute(
            "UPDATE stack SET primaryAssetId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
            vec![
                turso::Value::Text(primary.to_string()),
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(id.clone()),
            ],
        )
        .await?;
    }
    Ok(Json(stack_json(&state, &id, &auth).await?))
}

pub async fn delete_stack(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("stack.delete")?;
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE asset SET stackId = NULL, updatedAt = ?1 WHERE stackId = ?2",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    conn.execute(
        "DELETE FROM stack WHERE id = ?1",
        vec![turso::Value::Text(id)],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn delete_stacks(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("stack.delete")?;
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
    let conn = state.db.connect().await?;
    for id in ids {
        conn.execute(
            "UPDATE asset SET stackId = NULL, updatedAt = ?1 WHERE stackId = ?2",
            vec![
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(id.clone()),
            ],
        )
        .await?;
        conn.execute(
            "DELETE FROM stack WHERE id = ?1",
            vec![turso::Value::Text(id)],
        )
        .await?;
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn remove_asset_from_stack(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path((id, asset_id)): Path<(String, String)>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("stack.update")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT primaryAssetId FROM stack WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Asset not in stack".to_string()));
    };
    if text(&row, 0)? == asset_id {
        return Err(ApiError::BadRequest(
            "Cannot remove stack's primary asset".to_string(),
        ));
    }
    let changed = conn
        .execute(
            "UPDATE asset SET stackId = NULL, updatedAt = ?1 WHERE id = ?2 AND stackId = ?3",
            vec![
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(asset_id),
                turso::Value::Text(id),
            ],
        )
        .await?;
    if changed == 0 {
        return Err(ApiError::BadRequest("Asset not in stack".to_string()));
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}
