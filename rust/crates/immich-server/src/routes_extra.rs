use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth, hash_token, random_token};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

pub async fn create_api_key(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("apiKey.create")?;
    let permissions = body
        .get("permissions")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if permissions.is_empty() {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    if let Some(existing) = &auth.api_key_permissions {
        for permission in &permissions {
            if !existing
                .iter()
                .any(|item| item == "all" || item == permission)
            {
                return Err(ApiError::BadRequest(
                    "Cannot grant permissions you do not have".to_string(),
                ));
            }
        }
    }
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("API Key");
    let token = random_token();
    let hashed = hash_token(&token);
    let id = uuid::Uuid::new_v4().to_string();
    let now = auth::now_iso();
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO api_key (id, name, key, userId, createdAt, updatedAt, permissions, updateId) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        vec![
            turso::Value::Text(id.clone()),
            turso::Value::Text(name.to_string()),
            turso::Value::Blob(hashed),
            turso::Value::Text(auth.user.id.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(serde_json::to_string(&permissions).unwrap_or_else(|_| "[]".to_string())),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    let key = json!({
        "id": id,
        "name": name,
        "createdAt": now,
        "updatedAt": now,
        "permissions": permissions,
    });
    let mut response = key.clone();
    response["secret"] = Value::String(token);
    response["apiKey"] = key;
    Ok((StatusCode::CREATED, Json(response)))
}

pub async fn list_api_keys(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("apiKey.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, name, createdAt, updatedAt, permissions FROM api_key WHERE userId = ?1 ORDER BY createdAt DESC",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(api_key_json(&row)?);
    }
    Ok(Json(Value::Array(out)))
}

fn api_key_json(row: &turso::Row) -> ApiResult<Value> {
    let permissions: Value =
        serde_json::from_str(&crate::db::text(row, 4)?).unwrap_or_else(|_| json!([]));
    Ok(json!({
        "id": crate::db::text(row, 0)?,
        "name": crate::db::text(row, 1)?,
        "createdAt": crate::db::text(row, 2)?,
        "updatedAt": crate::db::text(row, 3)?,
        "permissions": permissions,
    }))
}

async fn fetch_api_key(state: &AppState, user_id: &str, id: &str) -> ApiResult<Option<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, name, createdAt, updatedAt, permissions FROM api_key WHERE id = ?1 AND userId = ?2",
            vec![
                turso::Value::Text(id.to_string()),
                turso::Value::Text(user_id.to_string()),
            ],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(api_key_json(&row)?)),
        None => Ok(None),
    }
}

pub async fn get_my_api_key(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    if auth.api_key_permissions.is_none() {
        return Err(ApiError::Forbidden(
            "Not authenticated with an API Key".to_string(),
        ));
    }
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id FROM api_key WHERE userId = ?1 ORDER BY createdAt DESC LIMIT 1",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::BadRequest("API Key not found".to_string()))?;
    let id = crate::db::text(&row, 0)?;
    let key = fetch_api_key(&state, &auth.user.id, &id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("API Key not found".to_string()))?;
    Ok(Json(key))
}

pub async fn get_api_key(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("apiKey.read")?;
    match fetch_api_key(&state, &auth.user.id, &id).await? {
        Some(key) => Ok(Json(key)),
        None => Err(ApiError::BadRequest("API Key not found".to_string())),
    }
}

pub async fn update_api_key(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("apiKey.update")?;
    let existing = fetch_api_key(&state, &auth.user.id, &id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("API Key not found".to_string()))?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| existing["name"].as_str().unwrap_or("API Key").to_string());
    let permissions = match body.get("permissions") {
        Some(value) => value.clone(),
        None => existing["permissions"].clone(),
    };
    if let Some(existing_permissions) = &auth.api_key_permissions {
        if let Some(items) = permissions.as_array() {
            for permission in items.iter().filter_map(Value::as_str) {
                if !existing_permissions
                    .iter()
                    .any(|item| item == "all" || item == permission)
                {
                    return Err(ApiError::BadRequest(
                        "Cannot grant permissions you do not have".to_string(),
                    ));
                }
            }
        }
    }
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE api_key SET name=?1, permissions=?2, updatedAt=?3, updateId=?4 WHERE id=?5 AND userId=?6",
        vec![
            turso::Value::Text(name),
            turso::Value::Text(permissions.to_string()),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id.clone()),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;
    Ok(Json(
        fetch_api_key(&state, &auth.user.id, &id)
            .await?
            .ok_or_else(|| ApiError::BadRequest("API Key not found".to_string()))?,
    ))
}

pub async fn rotate_api_key(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("apiKey.rotate")?;
    fetch_api_key(&state, &auth.user.id, &id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("API Key not found".to_string()))?;
    let token = random_token();
    let hashed = hash_token(&token);
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE api_key SET key=?1, updatedAt=?2, updateId=?3 WHERE id=?4 AND userId=?5",
        vec![
            turso::Value::Blob(hashed),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id.clone()),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;
    let key = fetch_api_key(&state, &auth.user.id, &id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("API Key not found".to_string()))?;
    let mut response = key.clone();
    response["secret"] = Value::String(token);
    response["apiKey"] = key;
    Ok(Json(response))
}

pub async fn delete_api_key(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("apiKey.delete")?;
    let existing = fetch_api_key(&state, &auth.user.id, &id).await?;
    if existing.is_none() {
        return Err(ApiError::BadRequest("API Key not found".to_string()));
    }
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM api_key WHERE id = ?1 AND userId = ?2",
        vec![
            turso::Value::Text(id),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn stub_no_content() -> EmptyResponse {
    EmptyResponse(StatusCode::NO_CONTENT)
}

pub async fn admin_config_stub() -> Json<Value> {
    Json(json!({"message": "not implemented"}))
}

pub async fn well_known() -> Json<Value> {
    Json(json!({"api": {"endpoint": "/api"}}))
}

pub async fn custom_css() -> (
    [(axum::http::header::HeaderName, &'static str); 1],
    &'static str,
) {
    ([(axum::http::header::CONTENT_TYPE, "text/css")], "")
}

pub async fn unused_headers(_headers: HeaderMap) {}

const QUEUES: &[&str] = &[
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

pub async fn queues_legacy(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    let queue = json!({
        "jobCounts": {
            "active": 0, "completed": 0, "delayed": 0, "failed": 0, "paused": 0,
            "waiting": 0, "waitingChildren": 0
        },
        "queueStatus": { "isActive": true, "isPaused": false }
    });
    let mut map = serde_json::Map::new();
    for name in QUEUES {
        map.insert((*name).to_string(), queue.clone());
    }
    Ok(Json(Value::Object(map)))
}

pub async fn queues_list(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    let mut out = Vec::new();
    for name in QUEUES {
        out.push(json!({
            "name": name,
            "isPaused": false,
            "jobCounts": {
                "active": 0, "completed": 0, "delayed": 0, "failed": 0, "paused": 0,
                "waiting": 0, "waitingChildren": 0
            }
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn queue_command(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    Ok(Json(json!({
        "jobCounts": {
            "active": 0, "completed": 0, "delayed": 0, "failed": 0, "paused": 0,
            "waiting": 0, "waitingChildren": 0
        },
        "queueStatus": { "isActive": true, "isPaused": false }
    })))
}
