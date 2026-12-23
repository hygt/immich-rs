use std::collections::HashMap;

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth, get_user_by_id};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

pub async fn empty_array(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Ok(Json(json!([])))
}

pub async fn ok_empty() -> EmptyResponse {
    EmptyResponse(StatusCode::OK)
}

pub async fn no_content(auth: CurrentAuth) -> EmptyResponse {
    let _ = auth;
    EmptyResponse(StatusCode::NO_CONTENT)
}

pub async fn created_empty(auth: CurrentAuth) -> EmptyResponse {
    let _ = auth;
    EmptyResponse(StatusCode::CREATED)
}

pub async fn admin_no_content(auth: CurrentAuth) -> ApiResult<EmptyResponse> {
    auth.require_admin()?;
    auth.require_permission("notification.create")?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn activity_statistics(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Ok(Json(json!({ "comments": 0, "likes": 0 })))
}

pub async fn create_activity(State(_state): State<AppState>, auth: CurrentAuth, ApiJson(body): ApiJson<Value>) -> ApiResult<Json<Value>> {
    let user = get_user_by_id(&_state, &auth.user.id, true)
        .await?
        .map(|user| user.to_user_response())
        .unwrap_or(Value::Null);
    Ok(Json(json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "type": body.get("type").cloned().unwrap_or(json!("comment")),
        "comment": body.get("comment").cloned().unwrap_or(Value::Null),
        "assetId": body.get("assetId").cloned().unwrap_or(Value::Null),
        "albumId": body.get("albumId").cloned().unwrap_or(Value::Null),
        "user": user,
        "createdAt": auth::now_iso(),
    })))
}

pub async fn memory_statistics(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Ok(Json(json!({ "total": 0 })))
}

pub async fn apprise_tags(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Ok(Json(json!({ "enabled": false, "tags": [] })))
}

pub async fn not_found(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Err(ApiError::NotFound("Not found".to_string()))
}

pub async fn oauth_not_enabled() -> ApiResult<Json<Value>> {
    Err(ApiError::BadRequest("OAuth is not enabled".to_string()))
}

pub async fn oauth_link_not_enabled(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Err(ApiError::BadRequest("OAuth is not enabled".to_string()))
}

pub async fn oauth_mobile_redirect(RawQuery(raw): RawQuery) -> Response {
    let query = raw.unwrap_or_default();
    let target = if query.is_empty() {
        "https://photos.immich.app/oauth/mobile-redirect".to_string()
    } else {
        format!("https://photos.immich.app/oauth/mobile-redirect?{query}")
    };
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, target)],
    )
        .into_response()
}

pub async fn passkey_not_enabled(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Err(ApiError::BadRequest("Passkeys are not enabled".to_string()))
}

pub async fn passkey_authentication_not_enabled() -> ApiResult<Json<Value>> {
    Err(ApiError::BadRequest("Passkeys are not enabled".to_string()))
}

pub async fn admin_config_fields(State(state): State<AppState>, auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminConfig.read")?;
    let defaults = crate::routes_config::default_config();
    let current = crate::routes_config::current_config(&state).await?;
    let mut fields = Vec::new();
    let mut stack = vec![(String::new(), defaults.clone())];
    while let Some((prefix, value)) = stack.pop() {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    let path = if prefix.is_empty() {
                        key
                    } else {
                        format!("{prefix}.{key}")
                    };
                    stack.push((path, child));
                }
            }
            _ => {
                let effective = pointer_value(&current, &prefix).unwrap_or(Value::Null);
                fields.push(json!({
                    "key": prefix,
                    "envName": format!("IMMICH_CONFIG_{}", prefix.replace('.', "_").to_uppercase()),
                    "value": effective,
                    "sources": [],
                    "isEditable": true,
                }));
            }
        }
    }
    fields.sort_by(|left, right| {
        left.get("key")
            .and_then(Value::as_str)
            .cmp(&right.get("key").and_then(Value::as_str))
    });
    Ok(Json(Value::Array(fields)))
}

fn pointer_value(value: &Value, dotted: &str) -> Option<Value> {
    let mut current = value;
    for part in dotted.split('.') {
        current = current.get(part)?;
    }
    Some(current.clone())
}

pub async fn admin_storage_template(
    State(_state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminConfig.read")?;
    let mut response = json!({
        "dayOptions": ["d", "dd"],
        "hourOptions": ["h", "hh", "H", "HH"],
        "minuteOptions": ["m", "mm"],
        "monthOptions": ["M", "MM", "MMM", "MMMM"],
        "secondOptions": ["s", "ss", "SSS"],
        "weekOptions": ["W", "WW"],
        "yearOptions": ["y", "yy"],
    });
    response["presets"] = Value::Array(
        crate::routes_config::STORAGE_PRESETS
            .iter()
            .map(|template| {
                json!({
                    "template": template,
                    "preview": crate::routes_config::render_storage_preview(template),
                })
            })
            .collect(),
    );
    Ok(Json(response))
}

pub async fn admin_storage_template_preview(
    State(_state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminConfig.update")?;
    let template = body.get("template").and_then(Value::as_str).unwrap_or("");
    if !crate::routes_config::validate_template(template) {
        return Err(ApiError::BadRequest(
            "Invalid storage template".to_string(),
        ));
    }
    Ok(Json(json!({
        "preview": crate::routes_config::render_storage_preview(template),
    })))
}

pub async fn video_stream_not_found(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.view")?;
    Err(ApiError::NotFound("Video transcoding is not available".to_string()))
}

pub async fn pin_code_stub(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Ok(Json(json!({ "pinCode": null })))
}

async fn resolve_user(state: &AppState, user_id: &str) -> ApiResult<crate::auth::UserRow> {
    get_user_by_id(state, user_id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))
}

pub async fn create_profile_image(
    State(state): State<AppState>,
    auth: CurrentAuth,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    auth.require_permission("userProfileImage.update")?;
    let mut data = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::BadRequest(format!("Invalid multipart form: {error}")))?
    {
        if field.name() == Some("file") || field.file_name().is_some() {
            data = Some(
                field
                    .bytes()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?
                    .to_vec(),
            );
            break;
        }
    }
    let Some(data) = data else {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    };
    let dir = state.config.media_location.join("profile");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let path = dir.join(format!("{}.jpg", auth.user.id));
    tokio::fs::write(&path, data)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let now = auth::now_iso();
    let path_string = crate::media_path::logical_path(&state, &path);
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE user SET profileImagePath = ?1, profileChangedAt = ?2, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
        vec![
            turso::Value::Text(path_string.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;
    Ok(Json(json!({
        "userId": auth.user.id,
        "profileImagePath": path_string,
        "profileChangedAt": now,
    })))
}

pub async fn delete_profile_image(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("userProfileImage.delete")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT profileImagePath FROM user WHERE id = ?1",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let path = match rows.next().await? {
        Some(row) => crate::db::text(&row, 0)?,
        None => String::new(),
    };
    drop(rows);
    if !path.is_empty() {
        let _ = tokio::fs::remove_file(crate::media_path::resolve_path(&state, &path)).await;
    }
    conn.execute(
        "UPDATE user SET profileImagePath = '', profileChangedAt = ?1, updatedAt = ?1, updateId = ?2 WHERE id = ?3",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn get_profile_image(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    auth.require_permission("userProfileImage.read")?;
    let user = resolve_user(&state, &id).await?;
    if user.profile_image_path.is_empty() {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let bytes = tokio::fs::read(crate::media_path::resolve_path(&state, &user.profile_image_path))
        .await
        .map_err(|_| ApiError::NotFound("Not found".to_string()))?;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .body(Body::from(bytes))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(response)
}

pub async fn calendar_heatmap(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("user.read")?;
    heatmap_for(&state, &auth.user.id, raw.as_deref()).await
}

pub async fn admin_calendar_heatmap(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.read")?;
    let _ = resolve_user(&state, &id).await?;
    heatmap_for(&state, &id, raw.as_deref()).await
}

async fn heatmap_for(state: &AppState, user_id: &str, raw: Option<&str>) -> ApiResult<Json<Value>> {
    let query = raw.unwrap_or("");
    let today = chrono::Utc::now().date_naive();
    let to = match auth::query_param(query, "to") {
        Some(value) => parse_heatmap_date(&value, "to")?,
        None => today,
    };
    let default_from = to - chrono::Duration::days(363);
    let from = match auth::query_param(query, "from") {
        Some(value) => parse_heatmap_date(&value, "from")?,
        None => default_from,
    };
    if from > to {
        return Err(ApiError::Validation(vec![json!({
            "path": "from",
            "message": "from must be before to",
        })]));
    }
    let kind = auth::query_param(query, "type").unwrap_or_else(|| "upload".to_string());
    let column = match kind.as_str() {
        "upload" => "createdAt",
        "taken" => "localDateTime",
        _ => {
            return Err(ApiError::Validation(vec![json!({
                "path": "type",
                "message": "Invalid option",
            })]));
        }
    };
    let conn = state.db.connect().await?;
    let sql = format!(
        "SELECT substr({column}, 1, 10) AS day, COUNT(*) FROM asset WHERE ownerId = ?1 AND deletedAt IS NULL AND substr({column}, 1, 10) >= ?2 AND substr({column}, 1, 10) <= ?3 GROUP BY day"
    );
    let mut rows = conn
        .query(
            sql,
            vec![
                turso::Value::Text(user_id.to_string()),
                turso::Value::Text(from.format("%Y-%m-%d").to_string()),
                turso::Value::Text(to.format("%Y-%m-%d").to_string()),
            ],
        )
        .await?;
    let mut counts = HashMap::new();
    while let Some(row) = rows.next().await? {
        let day = crate::db::text(&row, 0)?;
        let count = crate::db::integer(&row, 1)?;
        counts.insert(day, count);
    }
    let mut series = Vec::new();
    let mut total = 0i64;
    let mut cursor = from;
    while cursor <= to {
        let key = cursor.format("%Y-%m-%d").to_string();
        let count = *counts.get(&key).unwrap_or(&0);
        total += count;
        series.push(json!({ "date": key, "count": count }));
        cursor += chrono::Duration::days(1);
    }
    Ok(Json(json!({
        "from": from.format("%Y-%m-%d").to_string(),
        "to": to.format("%Y-%m-%d").to_string(),
        "series": series,
        "totalCount": total,
    })))
}

fn parse_heatmap_date(value: &str, field: &str) -> ApiResult<chrono::NaiveDate> {
    if let Ok(date) = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Ok(date);
    }
    if let Ok(datetime) = chrono::DateTime::parse_from_rfc3339(value) {
        return Ok(datetime.with_timezone(&chrono::Utc).date_naive());
    }
    Err(ApiError::Validation(vec![json!({
        "path": field,
        "message": "Invalid date",
    })]))
}

pub async fn admin_user_sessions(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminSession.read")?;
    let _ = resolve_user(&state, &id).await?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, createdAt, updatedAt, expiresAt, deviceOS, deviceType, appVersion, isPendingSyncReset FROM session WHERE userId = ?1 ORDER BY updatedAt DESC",
            vec![turso::Value::Text(id)],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(json!({
            "id": crate::db::text(&row, 0)?,
            "createdAt": crate::db::text(&row, 1)?,
            "updatedAt": crate::db::text(&row, 2)?,
            "expiresAt": crate::db::opt_text(&row, 3)?,
            "deviceOS": crate::db::text(&row, 4)?,
            "deviceType": crate::db::text(&row, 5)?,
            "appVersion": crate::db::opt_text(&row, 6)?,
            "isPendingSyncReset": crate::db::bool_int(&row, 7)?,
            "current": false,
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn admin_user_statistics(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.read")?;
    let _ = resolve_user(&state, &id).await?;
    let query = raw.unwrap_or_default();
    crate::routes_assets::asset_statistics_for(&state, &id, &query).await
}

pub async fn view_unique_paths(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("folder.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT DISTINCT originalPath FROM asset WHERE ownerId = ?1 AND deletedAt IS NULL ORDER BY originalPath",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut paths = std::collections::BTreeSet::new();
    while let Some(row) = rows.next().await? {
        let path = crate::db::text(&row, 0)?;
        let parent = std::path::Path::new(&path)
            .parent()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        paths.insert(parent);
    }
    Ok(Json(Value::Array(paths.into_iter().map(Value::String).collect())))
}

pub async fn view_folder(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("folder.read")?;
    let query = raw.unwrap_or_default();
    let path = auth::query_param(&query, "path").unwrap_or_default();
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, originalPath FROM asset WHERE ownerId = ?1 AND deletedAt IS NULL ORDER BY fileCreatedAt DESC",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        let original = crate::db::text(&row, 1)?;
        let parent = std::path::Path::new(&original)
            .parent()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        if parent == path || original == path {
            ids.push(crate::db::text(&row, 0)?);
        }
    }
    drop(rows);
    let mut out = Vec::new();
    for id in ids {
        if let Some(asset) = crate::routes_assets::get_asset_row(&state, &id).await? {
            out.push(crate::routes_assets::asset_json(&state, &asset, Some(&auth)).await?);
        }
    }
    Ok(Json(Value::Array(out)))
}

fn asset_file_json(row: &turso::Row) -> ApiResult<Value> {
    Ok(json!({
        "id": crate::db::text(row, 0)?,
        "assetId": crate::db::text(row, 1)?,
        "type": crate::db::text(row, 2)?,
        "path": crate::db::text(row, 3)?,
        "createdAt": crate::db::text(row, 4)?,
        "updatedAt": crate::db::text(row, 5)?,
        "isEdited": crate::db::bool_int(row, 6)?,
        "isProgressive": crate::db::bool_int(row, 7)?,
        "isTransparent": crate::db::bool_int(row, 8)?,
    }))
}

pub async fn search_asset_files(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("assetFile.read")?;
    let query = raw.unwrap_or_default();
    let asset_id = auth::query_param(&query, "assetId")
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT f.id, f.assetId, f.type, f.path, f.createdAt, f.updatedAt, f.isEdited, f.isProgressive, f.isTransparent FROM asset_file f JOIN asset a ON a.id = f.assetId WHERE f.assetId = ?1 AND a.ownerId = ?2 ORDER BY f.createdAt ASC",
            vec![
                turso::Value::Text(asset_id),
                turso::Value::Text(auth.user.id),
            ],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(asset_file_json(&row)?);
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_asset_file(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("assetFile.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT f.id, f.assetId, f.type, f.path, f.createdAt, f.updatedAt, f.isEdited, f.isProgressive, f.isTransparent FROM asset_file f JOIN asset a ON a.id = f.assetId WHERE f.id = ?1 AND a.ownerId = ?2",
            vec![
                turso::Value::Text(id),
                turso::Value::Text(auth.user.id),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::NotFound("Not found".to_string()));
    };
    Ok(Json(asset_file_json(&row)?))
}

pub async fn delete_asset_file(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("assetFile.delete")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT f.path FROM asset_file f JOIN asset a ON a.id = f.assetId WHERE f.id = ?1 AND a.ownerId = ?2",
            vec![
                turso::Value::Text(id.clone()),
                turso::Value::Text(auth.user.id),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::NotFound("Not found".to_string()));
    };
    let path = crate::db::text(&row, 0)?;
    drop(rows);
    let _ = tokio::fs::remove_file(crate::media_path::resolve_path(&state, &path)).await;
    conn.execute(
        "DELETE FROM asset_file WHERE id = ?1",
        vec![turso::Value::Text(id)],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn download_asset_file(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    auth.require_permission("assetFile.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT f.path FROM asset_file f JOIN asset a ON a.id = f.assetId WHERE f.id = ?1 AND a.ownerId = ?2",
            vec![
                turso::Value::Text(id),
                turso::Value::Text(auth.user.id),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::NotFound("Not found".to_string()));
    };
    let path = crate::db::text(&row, 0)?;
    let bytes = tokio::fs::read(crate::media_path::resolve_path(&state, &path))
        .await
        .map_err(|_| ApiError::NotFound("Not found".to_string()))?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(bytes))
        .map_err(|error| ApiError::Internal(error.to_string()))?)
}

pub async fn upsert_assets_metadata(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.update")?;
    let items = body.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    let conn = state.db.connect().await?;
    let now = auth::now_iso();
    let mut out = Vec::new();
    for item in items {
        let asset_id = item.get("assetId").and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str));
        let key = item.get("key").and_then(Value::as_str).unwrap_or("");
        let value = item.get("value").cloned().unwrap_or(Value::Null);
        let Some(asset_id) = asset_id else {
            return Err(ApiError::BadRequest("Validation failed".to_string()));
        };
        let mut rows = conn
            .query(
                "SELECT ownerId FROM asset WHERE id = ?1",
                vec![turso::Value::Text(asset_id.to_string())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            continue;
        };
        let owner = crate::db::text(&row, 0)?;
        drop(rows);
        if owner != auth.user.id {
            return Err(ApiError::BadRequest("Not found or no asset.update access".to_string()));
        }
        let value_text = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_string());
        conn.execute(
            "INSERT INTO asset_metadata (assetId, key, value, updateId, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(assetId, key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt, updateId = excluded.updateId",
            vec![
                turso::Value::Text(asset_id.to_string()),
                turso::Value::Text(key.to_string()),
                turso::Value::Text(value_text),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(now.clone()),
            ],
        )
        .await?;
        out.push(json!({ "key": key, "value": value, "updatedAt": now }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn delete_assets_metadata(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.update")?;
    let items = body.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    let conn = state.db.connect().await?;
    for item in items {
        let asset_id = item.get("assetId").and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str));
        let key = item.get("key").and_then(Value::as_str).unwrap_or("");
        if let Some(asset_id) = asset_id {
            let mut rows = conn
                .query(
                    "SELECT ownerId FROM asset WHERE id = ?1",
                    vec![turso::Value::Text(asset_id.to_string())],
                )
                .await?;
            let Some(row) = rows.next().await? else {
                continue;
            };
            let owner = crate::db::text(&row, 0)?;
            drop(rows);
            if owner != auth.user.id {
                continue;
            }
            conn.execute(
                "DELETE FROM asset_metadata WHERE assetId = ?1 AND key = ?2",
                vec![
                    turso::Value::Text(asset_id.to_string()),
                    turso::Value::Text(key.to_string()),
                ],
            )
            .await?;
        }
    }
    Ok(Json(Value::Array(Vec::new())))
}

pub async fn copy_asset(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("asset.update")?;
    let source_id = body.get("sourceId").and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let target_id = body.get("targetId").and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let source = crate::routes_assets::get_asset_row(&state, source_id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Not found or no asset.read access".to_string()))?;
    let target = crate::routes_assets::get_asset_row(&state, target_id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Not found or no asset.update access".to_string()))?;
    if source.owner_id != auth.user.id || target.owner_id != auth.user.id {
        return Err(ApiError::BadRequest("Not found or no asset.update access".to_string()));
    }
    let conn = state.db.connect().await?;
    if body.get("favorite").and_then(Value::as_bool).unwrap_or(true) {
        conn.execute(
            "UPDATE asset SET isFavorite = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
            vec![
                turso::Value::Integer(i64::from(source.is_favorite)),
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(target_id.to_string()),
            ],
        )
        .await?;
    }
    if body.get("albums").and_then(Value::as_bool).unwrap_or(true) {
        let mut rows = conn
            .query(
                "SELECT albumId, createdAt FROM album_asset WHERE assetId = ?1",
                vec![turso::Value::Text(source_id.to_string())],
            )
            .await?;
        let mut albums = Vec::new();
        while let Some(row) = rows.next().await? {
            albums.push((crate::db::text(&row, 0)?, crate::db::text(&row, 1)?));
        }
        drop(rows);
        for (album_id, created_at) in albums {
            conn.execute(
                "INSERT OR IGNORE INTO album_asset (albumId, assetId, createdAt, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?5)",
                vec![
                    turso::Value::Text(album_id),
                    turso::Value::Text(target_id.to_string()),
                    turso::Value::Text(created_at),
                    turso::Value::Text(auth::now_iso()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                ],
            )
            .await?;
        }
    }
    if body.get("stack").and_then(Value::as_bool).unwrap_or(true) {
        if let Some(stack_id) = &source.stack_id {
            conn.execute(
                "UPDATE asset SET stackId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                vec![
                    turso::Value::Text(stack_id.clone()),
                    turso::Value::Text(auth::now_iso()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(target_id.to_string()),
                ],
            )
            .await?;
        }
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn list_duplicates(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("duplicate.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT DISTINCT duplicateId FROM asset WHERE ownerId = ?1 AND duplicateId IS NOT NULL AND deletedAt IS NULL",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut group_ids = Vec::new();
    while let Some(row) = rows.next().await? {
        group_ids.push(crate::db::text(&row, 0)?);
    }
    drop(rows);
    let mut out = Vec::new();
    for duplicate_id in group_ids {
        let mut rows = conn
            .query(
                "SELECT id FROM asset WHERE ownerId = ?1 AND duplicateId = ?2 AND deletedAt IS NULL ORDER BY fileCreatedAt DESC",
                vec![
                    turso::Value::Text(auth.user.id.clone()),
                    turso::Value::Text(duplicate_id.clone()),
                ],
            )
            .await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            ids.push(crate::db::text(&row, 0)?);
        }
        drop(rows);
        let mut assets = Vec::new();
        for id in &ids {
            if let Some(asset) = crate::routes_assets::get_asset_row(&state, id).await? {
                assets.push(crate::routes_assets::asset_json(&state, &asset, Some(&auth)).await?);
            }
        }
        out.push(json!({
            "duplicateId": duplicate_id,
            "assets": assets,
            "suggestedKeepAssetIds": ids.first().cloned().map(|id| vec![id]).unwrap_or_default(),
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn delete_duplicate(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("duplicate.delete")?;
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE asset SET duplicateId = NULL, updatedAt = ?1, updateId = ?2 WHERE ownerId = ?3 AND duplicateId = ?4",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(auth.user.id.clone()),
            turso::Value::Text(id),
        ],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn delete_duplicates(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("duplicate.delete")?;
    let ids = body.get("ids").and_then(Value::as_array).cloned().unwrap_or_default();
    let conn = state.db.connect().await?;
    for id in ids {
        if let Some(id) = id.as_str() {
            conn.execute(
                "UPDATE asset SET duplicateId = NULL, updatedAt = ?1, updateId = ?2 WHERE ownerId = ?3 AND id = ?4",
                vec![
                    turso::Value::Text(auth::now_iso()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(auth.user.id.clone()),
                    turso::Value::Text(id.to_string()),
                ],
            )
            .await?;
        }
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn resolve_duplicates(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("duplicate.delete")?;
    let groups = body.get("groups").and_then(Value::as_array).cloned().unwrap_or_default();
    let conn = state.db.connect().await?;
    let mut results = Vec::new();
    for group in groups {
        let duplicate_id = group.get("duplicateId").and_then(Value::as_str).unwrap_or("");
        let keep = group.get("keepAssetIds").and_then(Value::as_array).cloned().unwrap_or_default();
        let trash = group.get("trashAssetIds").and_then(Value::as_array).cloned().unwrap_or_default();
        let keep_ids = keep.iter().filter_map(Value::as_str).collect::<std::collections::HashSet<_>>();
        let trash_ids = trash.iter().filter_map(Value::as_str).collect::<std::collections::HashSet<_>>();
        if keep_ids.iter().any(|id| trash_ids.contains(id)) {
            results.push(json!({ "id": duplicate_id, "success": false, "error": "validation", "errorMessage": "An asset cannot be in both keepAssetIds and trashAssetIds" }));
            continue;
        }
        let mut rows = conn
            .query(
                "SELECT id FROM asset WHERE ownerId = ?1 AND duplicateId = ?2 AND deletedAt IS NULL",
                vec![
                    turso::Value::Text(auth.user.id.clone()),
                    turso::Value::Text(duplicate_id.to_string()),
                ],
            )
            .await?;
        let mut group_ids = Vec::new();
        while let Some(row) = rows.next().await? {
            group_ids.push(crate::db::text(&row, 0)?);
        }
        drop(rows);
        let mut invalid = false;
        for asset_id in &group_ids {
            let in_keep = keep_ids.contains(asset_id.as_str());
            let in_trash = trash_ids.contains(asset_id.as_str());
            if in_keep && in_trash || !in_keep && !in_trash {
                invalid = true;
                break;
            }
        }
        if invalid {
            results.push(json!({ "id": duplicate_id, "success": false, "error": "validation", "errorMessage": "Every asset must be in either keepAssetIds or trashAssetIds" }));
            continue;
        }
        for asset_id in &group_ids {
            if let Some(keep_asset_id) = keep_ids.iter().next() {
                conn.execute(
                    "UPDATE asset SET duplicateId = NULL, updatedAt = ?1, updateId = ?2 WHERE ownerId = ?3 AND duplicateId = ?4",
                    vec![
                        turso::Value::Text(auth::now_iso()),
                        turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                        turso::Value::Text(auth.user.id.clone()),
                        turso::Value::Text(duplicate_id.to_string()),
                    ],
                )
                .await?;
                let _ = keep_asset_id;
            }
            if trash_ids.contains(asset_id.as_str()) {
                conn.execute(
                    "UPDATE asset SET deletedAt = ?1, status = 'trashed', updatedAt = ?1, updateId = ?2 WHERE id = ?3",
                    vec![
                        turso::Value::Text(auth::now_iso()),
                        turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                        turso::Value::Text(asset_id.clone()),
                    ],
                )
                .await?;
            }
        }
        results.push(json!({ "id": duplicate_id, "success": true }));
    }
    Ok(Json(Value::Array(results)))
}

pub async fn workflow_triggers(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Ok(Json(json!([])))
}
