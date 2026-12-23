use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth, hash_token, random_token};
use crate::db::{bool_int, text};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

fn session_json(row: &turso::Row, current_id: Option<&str>) -> ApiResult<Value> {
    let id = text(row, 0)?;
    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), json!(id));
    map.insert("createdAt".to_string(), json!(text(row, 1)?));
    map.insert("updatedAt".to_string(), json!(text(row, 2)?));
    map.insert(
        "current".to_string(),
        json!(current_id == Some(id.as_str())),
    );
    map.insert("deviceOS".to_string(), json!(text(row, 5)?));
    map.insert("deviceType".to_string(), json!(text(row, 6)?));
    map.insert(
        "appVersion".to_string(),
        json!(crate::db::opt_text(row, 7)?),
    );
    map.insert("isPendingSyncReset".to_string(), json!(bool_int(row, 8)?));
    if let Some(expires_at) = crate::db::opt_text(row, 3)? {
        map.insert("expiresAt".to_string(), json!(expires_at));
    }
    Ok(Value::Object(map))
}

pub async fn list_sessions(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("session.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, createdAt, updatedAt, expiresAt, userId, deviceOS, deviceType, appVersion, isPendingSyncReset FROM session WHERE userId = ?1 ORDER BY updatedAt DESC, createdAt DESC",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(session_json(&row, auth.session_id.as_deref())?);
    }
    Ok(Json(Value::Array(out)))
}

pub async fn delete_all_sessions(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("session.delete")?;
    let conn = state.db.connect().await?;
    if let Some(current) = &auth.session_id {
        conn.execute(
            "DELETE FROM session WHERE userId = ?1 AND id != ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(current.clone()),
            ],
        )
        .await?;
    } else {
        conn.execute(
            "DELETE FROM session WHERE userId = ?1",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn get_session(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("session.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, createdAt, updatedAt, expiresAt, userId, deviceOS, deviceType, appVersion, isPendingSyncReset FROM session WHERE id = ?1 AND userId = ?2",
            vec![
                turso::Value::Text(id),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest(
            "Not found or no authDevice.delete access".to_string(),
        ));
    };
    Ok(Json(session_json(&row, auth.session_id.as_deref())?))
}

pub async fn delete_session(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("authDevice.delete")?;
    let conn = state.db.connect().await?;
    let changed = conn
        .execute(
            "DELETE FROM session WHERE id = ?1 AND userId = ?2",
            vec![
                turso::Value::Text(id),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    if changed == 0 {
        return Err(ApiError::BadRequest(
            "Not found or no authDevice.delete access".to_string(),
        ));
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn update_session(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("session.update")?;
    let Some(is_pending) = body.get("isPendingSyncReset").and_then(Value::as_bool) else {
        return Err(ApiError::BadRequest("No fields to update".to_string()));
    };
    let conn = state.db.connect().await?;
    let changed = conn
        .execute(
            "UPDATE session SET isPendingSyncReset = ?1, updatedAt = ?2 WHERE id = ?3 AND userId = ?4",
            vec![
                turso::Value::Integer(i64::from(is_pending)),
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(id.clone()),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    if changed == 0 {
        return Err(ApiError::BadRequest(
            "Not found or no session.update access".to_string(),
        ));
    }
    let mut rows = conn
        .query(
            "SELECT id, createdAt, updatedAt, expiresAt, userId, deviceOS, deviceType, appVersion, isPendingSyncReset FROM session WHERE id = ?1",
            vec![turso::Value::Text(id)],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest(
            "Not found or no session.update access".to_string(),
        ));
    };
    Ok(Json(session_json(&row, None)?))
}

pub async fn lock_session(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("session.lock")?;
    let conn = state.db.connect().await?;
    let changed = conn
        .execute(
            "UPDATE session SET pinExpiresAt = NULL, updatedAt = ?1 WHERE id = ?2 AND userId = ?3",
            vec![
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(id),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    if changed == 0 {
        return Err(ApiError::BadRequest(
            "Not found or no session.lock access".to_string(),
        ));
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn create_session_endpoint(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("session.create")?;
    let Some(parent_id) = auth.session_id.clone() else {
        return Err(ApiError::BadRequest(
            "This endpoint can only be used with a session token".to_string(),
        ));
    };
    let duration = match body.get("duration") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_i64()
                .filter(|value| *value >= 1)
                .ok_or_else(|| {
                    ApiError::Validation(vec![json!({
                        "path": "duration",
                        "message": "Too small: expected number to be >=1",
                    })])
                })?,
        ),
    };
    let device_type = body
        .get("deviceType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let device_os = body
        .get("deviceOS")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let token = random_token();
    let hashed = hash_token(&token);
    let session_id = uuid::Uuid::new_v4().to_string();
    let now = auth::now_iso();
    let expires_at = duration.map(|seconds| {
        (chrono::Utc::now() + chrono::Duration::seconds(seconds))
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
    });
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO session (id, token, createdAt, updatedAt, expiresAt, userId, parentId, deviceType, deviceOS, appVersion, updateId, isPendingSyncReset, pinExpiresAt, oauthSid, oauthBearerToken)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, 0, NULL, NULL, NULL)",
        vec![
            turso::Value::Text(session_id.clone()),
            turso::Value::Blob(hashed),
            turso::Value::Text(now.clone()),
            turso::Value::Text(now),
            expires_at.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            turso::Value::Text(auth.user.id.clone()),
            turso::Value::Text(parent_id),
            turso::Value::Text(device_type),
            turso::Value::Text(device_os),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    let mut rows = conn
        .query(
            "SELECT id, createdAt, updatedAt, expiresAt, userId, deviceOS, deviceType, appVersion, isPendingSyncReset FROM session WHERE id = ?1",
            vec![turso::Value::Text(session_id)],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::Internal("Session creation failed".to_string()))?;
    let mut value = session_json(&row, None)?;
    value["token"] = Value::String(token);
    Ok((StatusCode::CREATED, Json(value)))
}
