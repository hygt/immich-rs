use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::db::{opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

fn normalize_color(color: &str) -> String {
    if color.starts_with('#') {
        color.to_string()
    } else {
        format!("#{color}")
    }
}

fn tag_json(row: &turso::Row) -> ApiResult<Value> {
    let value = text(&row, 2)?;
    let name = value.rsplit('/').next().unwrap_or(&value).to_string();
    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), json!(text(row, 0)?));
    if let Some(parent_id) = opt_text(row, 1)? {
        map.insert("parentId".to_string(), json!(parent_id));
    }
    map.insert("name".to_string(), json!(name));
    map.insert("value".to_string(), json!(value));
    map.insert("createdAt".to_string(), json!(text(row, 3)?));
    map.insert("updatedAt".to_string(), json!(text(row, 4)?));
    if let Some(color) = opt_text(row, 5)? {
        map.insert("color".to_string(), json!(color));
    }
    Ok(Value::Object(map))
}

const TAG_COLUMNS: &str = "id, parentId, value, createdAt, updatedAt, color";

async fn get_tag_row(state: &AppState, user_id: &str, value: &str) -> ApiResult<Option<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            format!("SELECT {TAG_COLUMNS} FROM tag WHERE userId = ?1 AND value = ?2"),
            vec![
                turso::Value::Text(user_id.to_string()),
                turso::Value::Text(value.to_string()),
            ],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(tag_json(&row)?)),
        None => Ok(None),
    }
}

async fn get_tag_by_id(state: &AppState, id: &str) -> ApiResult<Option<(String, Value)>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            format!("SELECT {TAG_COLUMNS}, userId FROM tag WHERE id = ?1"),
            vec![turso::Value::Text(id.to_string())],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some((text(&row, 6)?, tag_json(&row)?))),
        None => Ok(None),
    }
}

async fn ensure_tag_path(state: &AppState, user_id: &str, full_value: &str) -> ApiResult<Value> {
    let segments: Vec<&str> = full_value.split('/').collect();
    let mut current = String::new();
    let mut parent_id: Option<String> = None;
    let mut last: Option<Value> = None;
    let conn = state.db.connect().await?;
    for segment in segments {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(segment);
        let existing = get_tag_row(state, user_id, &current).await?;
        if let Some(tag) = existing {
            parent_id = tag
                .get("id")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            last = Some(tag);
            continue;
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = auth::now_iso();
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO tag (id, userId, value, createdAt, updatedAt, color, parentId, updateId) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7)",
                vec![
                    turso::Value::Text(id.clone()),
                    turso::Value::Text(user_id.to_string()),
                    turso::Value::Text(current.clone()),
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(now),
                    parent_id
                        .clone()
                        .map(turso::Value::Text)
                        .unwrap_or(turso::Value::Null),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                ],
            )
            .await?;
        if inserted > 0 {
            insert_tag_closure(&conn, &id, parent_id.as_deref()).await?;
        }
        let tag = get_tag_row(state, user_id, &current)
            .await?
            .ok_or_else(|| ApiError::Internal("Tag upsert failed".to_string()))?;
        parent_id = tag
            .get("id")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        last = Some(tag);
    }
    last.ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))
}

async fn insert_tag_closure(
    conn: &turso::Connection,
    tag_id: &str,
    parent_id: Option<&str>,
) -> ApiResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO tag_closure (id_ancestor, id_descendant) VALUES (?1, ?1)",
        vec![turso::Value::Text(tag_id.to_string())],
    )
    .await?;
    if let Some(parent_id) = parent_id {
        conn.execute(
            "INSERT OR IGNORE INTO tag_closure (id_ancestor, id_descendant) SELECT id_ancestor, ?1 FROM tag_closure WHERE id_descendant = ?2",
            vec![
                turso::Value::Text(tag_id.to_string()),
                turso::Value::Text(parent_id.to_string()),
            ],
        )
        .await?;
    }
    Ok(())
}

pub async fn create_tag(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("tag.create")?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    if name.is_empty() || name.contains('/') {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    let parent_id = body
        .get("parentId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let parent_value = if let Some(parent_id) = parent_id {
        let Some((owner_id, parent)) = get_tag_by_id(&state, parent_id).await? else {
            return Err(ApiError::BadRequest("Tag not found".to_string()));
        };
        if owner_id != auth.user.id {
            return Err(ApiError::BadRequest("Tag not found".to_string()));
        }
        Some(parent["value"].as_str().unwrap_or("").to_string())
    } else {
        None
    };
    let value = match parent_value {
        Some(parent_value) => format!("{parent_value}/{name}"),
        None => name.to_string(),
    };
    if get_tag_row(&state, &auth.user.id, &value).await?.is_some() {
        return Err(ApiError::BadRequest(
            "A tag with that name already exists".to_string(),
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = auth::now_iso();
    let color = body
        .get("color")
        .and_then(Value::as_str)
        .map(normalize_color);
    let color = color.as_deref();
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO tag (id, userId, value, createdAt, updatedAt, color, parentId, updateId) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        vec![
            turso::Value::Text(id.clone()),
            turso::Value::Text(auth.user.id.clone()),
            turso::Value::Text(value),
            turso::Value::Text(now.clone()),
            turso::Value::Text(now),
            color.map(|value| turso::Value::Text(value.to_string())).unwrap_or(turso::Value::Null),
            parent_id.map(|value| turso::Value::Text(value.to_string())).unwrap_or(turso::Value::Null),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    insert_tag_closure(&conn, &id, parent_id).await?;
    let tag = get_tag_by_id(&state, &id)
        .await?
        .ok_or_else(|| ApiError::Internal("Tag not found".to_string()))?
        .1;
    Ok((StatusCode::CREATED, Json(tag)))
}

pub async fn list_tags(State(state): State<AppState>, auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            format!("SELECT {TAG_COLUMNS} FROM tag WHERE userId = ?1 ORDER BY value"),
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(tag_json(&row)?);
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_tag(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.read")?;
    let Some((owner, tag)) = get_tag_by_id(&state, &id).await? else {
        return Err(ApiError::BadRequest("Tag not found".to_string()));
    };
    if owner != auth.user.id {
        return Err(ApiError::BadRequest("Tag not found".to_string()));
    }
    Ok(Json(tag))
}

pub async fn update_tag(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.update")?;
    let Some((owner, tag)) = get_tag_by_id(&state, &id).await? else {
        return Err(ApiError::BadRequest("Tag not found".to_string()));
    };
    if owner != auth.user.id {
        return Err(ApiError::BadRequest("Tag not found".to_string()));
    }
    let new_name = body.get("name").and_then(Value::as_str);
    let new_color = body.get("color");
    let existing_value = tag["value"].as_str().unwrap_or("");
    let value = if let Some(new_name) = new_name {
        let parts: Vec<&str> = existing_value.split('/').collect();
        let mut parts = parts;
        if let Some(last) = parts.last_mut() {
            *last = new_name;
        }
        parts.join("/")
    } else {
        existing_value.to_string()
    };
    let conn = state.db.connect().await?;
    let color = match new_color {
        Some(Value::String(color)) => Some(normalize_color(color)),
        Some(Value::Null) => None,
        _ => tag
            .get("color")
            .and_then(Value::as_str)
            .map(ToString::to_string),
    };
    conn.execute(
        "UPDATE tag SET value = ?1, color = ?2, updatedAt = ?3, updateId = ?4 WHERE id = ?5",
        vec![
            turso::Value::Text(value),
            color.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    let tag = get_tag_by_id(&state, &id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Tag not found".to_string()))?
        .1;
    Ok(Json(tag))
}

pub async fn delete_tag(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("tag.delete")?;
    let Some((owner, _)) = get_tag_by_id(&state, &id).await? else {
        return Err(ApiError::BadRequest("Tag not found".to_string()));
    };
    if owner != auth.user.id {
        return Err(ApiError::BadRequest("Tag not found".to_string()));
    }
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM tag WHERE id = ?1",
        vec![turso::Value::Text(id)],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn upsert_tags(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.create")?;
    let mut out = Vec::new();
    if let Some(tags) = body.get("tags").and_then(Value::as_array) {
        for tag in tags.iter().filter_map(Value::as_str) {
            out.push(ensure_tag_path(&state, &auth.user.id, tag).await?);
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn bulk_tag_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.asset")?;
    let tag_ids: Vec<String> = body
        .get("tagIds")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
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
    let conn = state.db.connect().await?;
    let mut changed_assets = std::collections::HashSet::new();
    for tag_id in tag_ids {
        let Some((owner, _)) = get_tag_by_id(&state, &tag_id).await? else {
            continue;
        };
        if owner != auth.user.id {
            continue;
        }
        for asset_id in &asset_ids {
            let Some(asset) = crate::routes_assets::get_asset_row(&state, asset_id).await? else {
                continue;
            };
            if asset.owner_id != auth.user.id {
                continue;
            }
            let changed = conn
                .execute(
                    "INSERT OR IGNORE INTO tag_asset (assetId, tagId) VALUES (?1, ?2)",
                    vec![
                        turso::Value::Text(asset_id.clone()),
                        turso::Value::Text(tag_id.clone()),
                    ],
                )
                .await?;
            if changed > 0 {
                changed_assets.insert(asset_id.clone());
            }
        }
    }
    Ok(Json(json!({ "count": changed_assets.len() })))
}

pub async fn bulk_untag_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.asset")?;
    let tag_ids: Vec<String> = body
        .get("tagIds")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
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
    let conn = state.db.connect().await?;
    let mut changed_assets = std::collections::HashSet::new();
    for tag_id in tag_ids {
        let Some((owner, _)) = get_tag_by_id(&state, &tag_id).await? else {
            continue;
        };
        if owner != auth.user.id {
            continue;
        }
        for asset_id in &asset_ids {
            let changed = conn
                .execute(
                    "DELETE FROM tag_asset WHERE assetId = ?1 AND tagId = ?2",
                    vec![
                        turso::Value::Text(asset_id.clone()),
                        turso::Value::Text(tag_id.clone()),
                    ],
                )
                .await?;
            if changed > 0 {
                changed_assets.insert(asset_id.clone());
            }
        }
    }
    Ok(Json(json!({ "count": changed_assets.len() })))
}

pub async fn tags_for_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.read")?;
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
    let conn = state.db.connect().await?;
    let mut results: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for asset_id in asset_ids {
        let mut rows = conn
            .query(
                "SELECT tagId FROM tag_asset WHERE assetId = ?1",
                vec![turso::Value::Text(asset_id.clone())],
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let tag_id = text(&row, 0)?;
            results.entry(tag_id).or_default().push(asset_id.clone());
        }
    }
    let out = results
        .into_iter()
        .map(|(tag_id, asset_ids)| json!({ "tagId": tag_id, "assetIds": asset_ids }))
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn tag_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.asset")?;
    let Some((owner, _)) = get_tag_by_id(&state, &id).await? else {
        return Err(ApiError::BadRequest("Tag not found".to_string()));
    };
    if owner != auth.user.id {
        return Err(ApiError::BadRequest(
            "Not found or no tag.asset access".to_string(),
        ));
    }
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
    let mut results = Vec::new();
    for asset_id in ids {
        let Some(asset) = crate::routes_assets::get_asset_row(&state, &asset_id).await? else {
            results.push(json!({ "id": asset_id, "success": false, "error": "not_found" }));
            continue;
        };
        if asset.owner_id != auth.user.id {
            results.push(json!({ "id": asset_id, "success": false, "error": "no_permission" }));
            continue;
        }
        let changed = conn
            .execute(
                "INSERT OR IGNORE INTO tag_asset (assetId, tagId) VALUES (?1, ?2)",
                vec![
                    turso::Value::Text(asset_id.clone()),
                    turso::Value::Text(id.clone()),
                ],
            )
            .await?;
        if changed > 0 {
            results.push(json!({ "id": asset_id, "success": true }));
        } else {
            results.push(json!({ "id": asset_id, "success": false, "error": "duplicate" }));
        }
    }
    Ok(Json(Value::Array(results)))
}

pub async fn untag_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("tag.asset")?;
    let Some((owner, _)) = get_tag_by_id(&state, &id).await? else {
        return Err(ApiError::BadRequest("Tag not found".to_string()));
    };
    if owner != auth.user.id {
        return Err(ApiError::BadRequest(
            "Not found or no tag.asset access".to_string(),
        ));
    }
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
    let mut results = Vec::new();
    for asset_id in ids {
        let changed = conn
            .execute(
                "DELETE FROM tag_asset WHERE assetId = ?1 AND tagId = ?2",
                vec![
                    turso::Value::Text(asset_id.clone()),
                    turso::Value::Text(id.clone()),
                ],
            )
            .await?;
        if changed > 0 {
            results.push(json!({ "id": asset_id, "success": true }));
        } else {
            results.push(json!({ "id": asset_id, "success": false, "error": "not_found" }));
        }
    }
    Ok(Json(Value::Array(results)))
}
