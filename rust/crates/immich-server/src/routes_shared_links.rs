use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{Html, IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::db::{bool_int, opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

fn random_key() -> String {
    let bytes = format!(
        "{}{}{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    URL_SAFE_NO_PAD.encode(bytes.as_bytes()[..50].to_vec())
}

async fn link_row_to_json(state: &AppState, link_id: &str) -> ApiResult<Option<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, description, userId, key, type, createdAt, expiresAt, allowUpload, albumId, allowDownload, showExif, password, slug FROM shared_link WHERE id = ?1",
            vec![turso::Value::Text(link_id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    let album_id = opt_text(&row, 8)?;
    let link_type = text(&row, 4)?;
    let mut assets = Vec::new();
    if link_type == "INDIVIDUAL" {
        let mut asset_rows = conn
            .query(
                "SELECT a.id FROM shared_link_asset sla JOIN asset a ON a.id = sla.assetId WHERE sla.sharedLinkId = ?1 AND a.deletedAt IS NULL",
                vec![turso::Value::Text(link_id.to_string())],
            )
            .await?;
        let mut asset_ids = Vec::new();
        while let Some(row) = asset_rows.next().await? {
            asset_ids.push(text(&row, 0)?);
        }
        for asset_id in asset_ids {
            if let Some(asset) = crate::routes_assets::get_asset_row(state, &asset_id).await? {
                assets.push(crate::routes_assets::asset_json(state, &asset, None).await?);
            }
        }
    } else if let Some(album_id) = &album_id {
        let mut asset_rows = conn
            .query(
                "SELECT a.id FROM album_asset aa JOIN asset a ON a.id = aa.assetId WHERE aa.albumId = ?1 AND a.deletedAt IS NULL",
                vec![turso::Value::Text(album_id.clone())],
            )
            .await?;
        while let Some(row) = asset_rows.next().await? {
            assets.push(json!({ "id": text(&row, 0)? }));
        }
    }
    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), json!(text(&row, 0)?));
    map.insert("description".to_string(), json!(opt_text(&row, 1)?));
    map.insert("userId".to_string(), json!(text(&row, 2)?));
    map.insert("key".to_string(), json!(text(&row, 3)?));
    map.insert("type".to_string(), json!(link_type));
    map.insert("createdAt".to_string(), json!(text(&row, 5)?));
    map.insert("expiresAt".to_string(), json!(opt_text(&row, 6)?));
    map.insert("allowUpload".to_string(), json!(bool_int(&row, 7)?));
    map.insert("allowDownload".to_string(), json!(bool_int(&row, 9)?));
    map.insert("showMetadata".to_string(), json!(bool_int(&row, 10)?));
    map.insert("password".to_string(), json!(opt_text(&row, 11)?));
    map.insert("slug".to_string(), json!(opt_text(&row, 12)?));
    let show_metadata = bool_int(&row, 10)?;
    if !show_metadata {
        for asset in assets.iter_mut() {
            if let Some(object) = asset.as_object_mut() {
                object.remove("exifInfo");
                object.remove("fileCreatedAt");
                object.remove("fileModifiedAt");
                object.remove("originalPath");
                object.remove("originalFileName");
                object.remove("originalFilename");
                object.insert("hasMetadata".to_string(), Value::Bool(false));
            }
        }
    }
    map.insert("assets".to_string(), Value::Array(assets));
    if let Some(album_id) = album_id {
        let mut album = crate::routes_albums::album_json(state, &album_id, None, false).await?;
        if let Some(object) = album.as_object_mut() {
            object.insert("albumUsers".to_string(), Value::Array(Vec::new()));
        }
        map.insert("album".to_string(), album);
    }
    Ok(Some(Value::Object(map)))
}

pub async fn list_shared_links(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("sharedLink.read")?;
    if auth.shared_link.is_some() {
        return Err(ApiError::Forbidden("Forbidden".to_string()));
    }
    let query = raw.unwrap_or_default();
    let id_filter = auth::query_param(&query, "id");
    let album_filter = auth::query_param(&query, "albumId");
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id FROM shared_link WHERE userId = ?1 ORDER BY createdAt",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(text(&row, 0)?);
    }
    let mut out = Vec::new();
    for id in ids {
        if let Some(filter) = &id_filter {
            if &id != filter {
                continue;
            }
        }
        if let Some(filter) = &album_filter {
            let mut check = conn
                .query(
                    "SELECT 1 FROM shared_link WHERE id = ?1 AND albumId = ?2",
                    vec![
                        turso::Value::Text(id.clone()),
                        turso::Value::Text(filter.clone()),
                    ],
                )
                .await?;
            if check.next().await?.is_none() {
                continue;
            }
        }
        if let Some(value) = link_row_to_json(&state, &id).await? {
            out.push(value);
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn create_shared_link(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("sharedLink.create")?;
    if auth.shared_link.is_some() {
        return Err(ApiError::Forbidden("Forbidden".to_string()));
    }
    let link_type = body
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?
        .to_string();
    if link_type != "ALBUM" && link_type != "INDIVIDUAL" {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    let album_id = body
        .get("albumId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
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
    if link_type == "ALBUM" && album_id.is_none() {
        return Err(ApiError::BadRequest("Invalid albumId".to_string()));
    }
    if link_type == "INDIVIDUAL" && asset_ids.is_empty() {
        return Err(ApiError::BadRequest("Invalid assetIds".to_string()));
    }
    if let Some(album_id) = &album_id {
        let role = crate::routes_albums::album_access_role(&state, album_id, &auth.user.id).await?;
        if !matches!(role.as_deref(), Some("owner" | "editor")) {
            return Err(ApiError::BadRequest(
                "Not found or no album.share access".to_string(),
            ));
        }
    }
    for asset_id in &asset_ids {
        let Some(asset) = crate::routes_assets::get_asset_row(&state, asset_id).await? else {
            return Err(ApiError::BadRequest(
                "Not found or no asset.share access".to_string(),
            ));
        };
        if asset.owner_id != auth.user.id {
            return Err(ApiError::BadRequest(
                "Not found or no asset.share access".to_string(),
            ));
        }
    }
    let show_metadata = body
        .get("showMetadata")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let allow_download = body
        .get("allowDownload")
        .and_then(Value::as_bool)
        .unwrap_or(true)
        && show_metadata;
    let allow_upload = body
        .get("allowUpload")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let now = auth::now_iso();
    let id = uuid::Uuid::new_v4().to_string();
    let key = random_key();
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO shared_link (id, description, userId, key, type, createdAt, expiresAt, allowUpload, albumId, allowDownload, showExif, password, slug) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        vec![
            turso::Value::Text(id.clone()),
            body.get("description")
                .and_then(Value::as_str)
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
            turso::Value::Text(auth.user.id.clone()),
            turso::Value::Text(key),
            turso::Value::Text(link_type),
            turso::Value::Text(now),
            body.get("expiresAt")
                .and_then(Value::as_str)
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
            turso::Value::Integer(i64::from(allow_upload)),
            album_id
                .clone()
                .map(turso::Value::Text)
                .unwrap_or(turso::Value::Null),
            turso::Value::Integer(i64::from(allow_download)),
            turso::Value::Integer(i64::from(show_metadata)),
            body.get("password")
                .and_then(Value::as_str)
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
            body.get("slug")
                .and_then(Value::as_str)
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
        ],
    )
    .await?;
    for asset_id in asset_ids {
        conn.execute(
            "INSERT OR IGNORE INTO shared_link_asset (assetId, sharedLinkId) VALUES (?1, ?2)",
            vec![turso::Value::Text(asset_id), turso::Value::Text(id.clone())],
        )
        .await?;
    }
    let link = link_row_to_json(&state, &id)
        .await?
        .ok_or_else(|| ApiError::Internal("Shared link not found".to_string()))?;
    Ok((StatusCode::CREATED, Json(link)))
}

pub async fn get_shared_link(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("sharedLink.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT userId FROM shared_link WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    };
    if text(&row, 0)? != auth.user.id {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    }
    match link_row_to_json(&state, &id).await? {
        Some(link) => Ok(Json(link)),
        None => Err(ApiError::BadRequest("Shared link not found".to_string())),
    }
}

pub async fn update_shared_link(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("sharedLink.update")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT userId FROM shared_link WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    };
    if text(&row, 0)? != auth.user.id {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    }
    let mut sets = Vec::new();
    let mut params = Vec::new();
    let mut next = 1;
    for (field, column) in [
        ("description", "description"),
        ("password", "password"),
        ("expiresAt", "expiresAt"),
        ("slug", "slug"),
    ] {
        if let Some(value) = body.get(field) {
            sets.push(format!("{column} = ?{next}"));
            params.push(
                value
                    .as_str()
                    .map(|value| turso::Value::Text(value.to_string()))
                    .unwrap_or(turso::Value::Null),
            );
            next += 1;
        }
    }
    for (field, column) in [
        ("allowUpload", "allowUpload"),
        ("allowDownload", "allowDownload"),
        ("showMetadata", "showExif"),
    ] {
        if let Some(value) = body.get(field).and_then(Value::as_bool) {
            sets.push(format!("{column} = ?{next}"));
            params.push(turso::Value::Integer(i64::from(value)));
            next += 1;
        }
    }
    if !sets.is_empty() {
        params.push(turso::Value::Text(id.clone()));
        conn.execute(
            format!(
                "UPDATE shared_link SET {} WHERE id = ?{next}",
                sets.join(", ")
            ),
            params,
        )
        .await?;
    }
    match link_row_to_json(&state, &id).await? {
        Some(link) => Ok(Json(link)),
        None => Err(ApiError::BadRequest("Shared link not found".to_string())),
    }
}

pub async fn delete_shared_link(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("sharedLink.delete")?;
    let conn = state.db.connect().await?;
    let changed = conn
        .execute(
            "DELETE FROM shared_link WHERE id = ?1 AND userId = ?2",
            vec![
                turso::Value::Text(id),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    if changed == 0 {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn get_my_shared_link(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    let link = auth
        .shared_link
        .as_ref()
        .ok_or_else(|| ApiError::Forbidden("Forbidden".to_string()))?;
    let link = link_row_to_json(&state, &link.id)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Invalid shared link".to_string()))?;
    Ok(Json(link))
}

pub async fn login_shared_link(
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Response> {
    let query = raw.unwrap_or_default();
    let key = auth::query_param(&query, "key");
    let slug = auth::query_param(&query, "slug");
    let conn = state.db.connect().await?;
    let (sql, value) = if let Some(key) = key {
        ("SELECT id, password FROM shared_link WHERE key = ?1", key)
    } else if let Some(slug) = slug {
        ("SELECT id, password FROM shared_link WHERE slug = ?1", slug)
    } else {
        return Err(ApiError::Unauthorized("Invalid share key".to_string()));
    };
    let mut rows = conn.query(sql, vec![turso::Value::Text(value)]).await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::Unauthorized("Invalid share key".to_string()));
    };
    let link_id = text(&row, 0)?;
    let password = opt_text(&row, 1)?;
    let Some(password) = password else {
        return Err(ApiError::BadRequest(
            "Shared link is not password protected".to_string(),
        ));
    };
    if body.get("password").and_then(Value::as_str) != Some(password.as_str()) {
        return Err(ApiError::Unauthorized("Invalid password".to_string()));
    }
    let link_json = link_row_to_json(&state, &link_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("Not found".to_string()))?;
    let mut response = (
        StatusCode::CREATED,
        Json(json!({ "sharedLink": link_json, "token": link_id })),
    )
        .into_response();
    if let Ok(cookie) = HeaderValue::from_str(&format!(
        "immich_shared_link_token={}; Path=/; HttpOnly; SameSite=Lax",
        link_id
    )) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

pub async fn share_page_key(
    State(state): State<AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    share_page(&state, &headers, "key", &key).await
}

pub async fn share_page_slug(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    share_page(&state, &headers, "slug", &slug).await
}

async fn share_page(state: &AppState, headers: &HeaderMap, field: &str, value: &str) -> Response {
    let conn = match state.db.connect().await {
        Ok(conn) => conn,
        Err(error) => return error.into_response(),
    };
    let sql = if field == "key" {
        "SELECT id, key, type, userId, albumId, expiresAt FROM shared_link WHERE key = ?1"
    } else {
        "SELECT id, key, type, userId, albumId, expiresAt FROM shared_link WHERE slug = ?1"
    };
    let mut rows = match conn
        .query(sql, vec![turso::Value::Text(value.to_string())])
        .await
    {
        Ok(rows) => rows,
        Err(error) => return ApiError::from(error).into_response(),
    };
    let not_found = || {
        let mut response = Html(
            "<!doctype html><html><head><title>Immich</title></head><body></body></html>"
                .to_string(),
        )
        .into_response();
        *response.status_mut() = StatusCode::NOT_FOUND;
        response
    };
    let row = match rows.next().await {
        Ok(Some(row)) => row,
        _ => return not_found(),
    };
    let link_id = text(&row, 0).unwrap_or_default();
    let key = text(&row, 1).unwrap_or_default();
    let link_type = text(&row, 2).unwrap_or_default();
    let user_id = text(&row, 3).unwrap_or_default();
    let album_id = opt_text(&row, 4).ok().flatten();
    if let Some(expires_at) = opt_text(&row, 5).ok().flatten() {
        if auth::parse_iso(&expires_at) <= chrono::Utc::now() {
            return not_found();
        }
    }
    if auth::get_user_by_id(state, &user_id, false)
        .await
        .ok()
        .flatten()
        .is_none()
    {
        return not_found();
    }
    let mut count_rows = if let Some(album_id) = &album_id {
        match conn
            .query(
                "SELECT COUNT(*) FROM album_asset aa JOIN asset a ON a.id = aa.assetId WHERE aa.albumId = ?1 AND a.deletedAt IS NULL",
                vec![turso::Value::Text(album_id.clone())],
            )
            .await
        {
            Ok(rows) => rows,
            Err(_) => return not_found(),
        }
    } else {
        match conn
            .query(
                "SELECT COUNT(*) FROM shared_link_asset sla JOIN asset a ON a.id = sla.assetId WHERE sla.sharedLinkId = ?1 AND a.deletedAt IS NULL",
                vec![turso::Value::Text(link_id.clone())],
            )
            .await
        {
            Ok(rows) => rows,
            Err(_) => return not_found(),
        }
    };
    let count = match count_rows.next().await {
        Ok(Some(row)) => crate::db::integer(&row, 0).unwrap_or(0),
        _ => 0,
    };
    let mut asset_rows = if let Some(album_id) = &album_id {
        match conn
            .query(
                "SELECT a.id FROM album_asset aa JOIN asset a ON a.id = aa.assetId WHERE aa.albumId = ?1 AND a.deletedAt IS NULL LIMIT 1",
                vec![turso::Value::Text(album_id.clone())],
            )
            .await
        {
            Ok(rows) => rows,
            Err(_) => return not_found(),
        }
    } else {
        match conn
            .query(
                "SELECT a.id FROM shared_link_asset sla JOIN asset a ON a.id = sla.assetId WHERE sla.sharedLinkId = ?1 AND a.deletedAt IS NULL LIMIT 1",
                vec![turso::Value::Text(link_id.clone())],
            )
            .await
        {
            Ok(rows) => rows,
            Err(_) => return not_found(),
        }
    };
    let first_asset_id = match asset_rows.next().await {
        Ok(Some(row)) => opt_text(&row, 0).ok().flatten(),
        _ => None,
    };
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty());
    let base = match host {
        Some(host) => format!("http://{host}"),
        None => "https://my.immich.app".to_string(),
    };
    let image = match &first_asset_id {
        Some(asset_id) => format!("{base}/api/assets/{asset_id}/thumbnail?key={key}"),
        None => base,
    };
    let title = if link_type == "ALBUM" {
        "Shared Album"
    } else {
        "Shared Photos"
    };
    let description = format!("{count} shared photos &amp; videos");
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Immich</title><meta name=\"description\" content=\"{description}\" /><meta property=\"og:type\" content=\"website\" /><meta property=\"og:title\" content=\"{title}\" /><meta property=\"og:description\" content=\"{description}\" /><meta property=\"og:image\" content=\"{image}\" /></head><body><div id=\"app\"></div></body></html>"
    );
    Html(html).into_response()
}

pub async fn add_link_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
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
    let mut link_rows = conn
        .query(
            "SELECT userId, type FROM shared_link WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    let Some(link_row) = link_rows.next().await? else {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    };
    if text(&link_row, 0)? != auth.user.id {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    }
    if text(&link_row, 1)? != "INDIVIDUAL" {
        return Err(ApiError::BadRequest("Invalid shared link type".to_string()));
    }
    drop(link_rows);
    let mut results = Vec::new();
    for asset_id in asset_ids {
        let Some(asset) = crate::routes_assets::get_asset_row(&state, &asset_id).await? else {
            results.push(json!({ "assetId": asset_id, "success": false, "error": "not_found" }));
            continue;
        };
        if asset.owner_id != auth.user.id {
            results
                .push(json!({ "assetId": asset_id, "success": false, "error": "no_permission" }));
            continue;
        }
        let changed = conn
            .execute(
                "INSERT OR IGNORE INTO shared_link_asset (assetId, sharedLinkId) VALUES (?1, ?2)",
                vec![
                    turso::Value::Text(asset_id.clone()),
                    turso::Value::Text(id.clone()),
                ],
            )
            .await?;
        if changed > 0 {
            results.push(json!({ "assetId": asset_id, "success": true }));
        } else {
            results.push(json!({ "assetId": asset_id, "success": false, "error": "duplicate" }));
        }
    }
    Ok(Json(Value::Array(results)))
}

pub async fn remove_link_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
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
    let mut link_rows = conn
        .query(
            "SELECT userId, type FROM shared_link WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    let Some(link_row) = link_rows.next().await? else {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    };
    if text(&link_row, 0)? != auth.user.id {
        return Err(ApiError::BadRequest("Shared link not found".to_string()));
    }
    if text(&link_row, 1)? != "INDIVIDUAL" {
        return Err(ApiError::BadRequest("Invalid shared link type".to_string()));
    }
    drop(link_rows);
    let mut results = Vec::new();
    for asset_id in asset_ids {
        let changed = conn
            .execute(
                "DELETE FROM shared_link_asset WHERE assetId = ?1 AND sharedLinkId = ?2",
                vec![
                    turso::Value::Text(asset_id.clone()),
                    turso::Value::Text(id.clone()),
                ],
            )
            .await?;
        if changed > 0 {
            results.push(json!({ "assetId": asset_id, "success": true }));
        } else {
            results.push(json!({ "assetId": asset_id, "success": false, "error": "not_found" }));
        }
    }
    Ok(Json(Value::Array(results)))
}
