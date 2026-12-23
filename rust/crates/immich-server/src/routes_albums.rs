use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth, get_user_by_id};
use crate::db::{bool_int, integer, opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

fn parse_bool_query(query: &str, key: &str) -> Option<bool> {
    auth::query_param(query, key).map(|value| matches!(value.as_str(), "true" | "1"))
}

pub async fn album_access_role(
    state: &AppState,
    album_id: &str,
    user_id: &str,
) -> ApiResult<Option<String>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT role FROM album_user WHERE albumId = ?1 AND userId = ?2",
            vec![
                turso::Value::Text(album_id.to_string()),
                turso::Value::Text(user_id.to_string()),
            ],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(text(&row, 0)?)),
        None => Ok(None),
    }
}

async fn require_album_read(
    state: &AppState,
    auth: &CurrentAuth,
    album_id: &str,
) -> ApiResult<String> {
    auth.require_permission("album.read")?;
    match album_access_role(state, album_id, &auth.user.id).await? {
        Some(role) => Ok(role),
        None => Err(ApiError::BadRequest(
            "Not found or no album.read access".to_string(),
        )),
    }
}

async fn require_album_editor(
    state: &AppState,
    auth: &CurrentAuth,
    album_id: &str,
    permission: &str,
    action: &str,
) -> ApiResult<String> {
    auth.require_permission(permission)?;
    match album_access_role(state, album_id, &auth.user.id).await? {
        Some(role) if role == "owner" || role == "editor" => Ok(role),
        _ => Err(ApiError::BadRequest(format!(
            "Not found or no {action} access"
        ))),
    }
}

async fn require_album_owner(
    state: &AppState,
    auth: &CurrentAuth,
    album_id: &str,
    permission: &str,
    action: &str,
) -> ApiResult<String> {
    auth.require_permission(permission)?;
    match album_access_role(state, album_id, &auth.user.id).await? {
        Some(role) if role == "owner" => Ok(role),
        Some(role) if role == "editor" && action == "album.share" => Err(ApiError::BadRequest(
            "Not found or no album.share access".to_string(),
        )),
        _ => Err(ApiError::BadRequest(format!(
            "Not found or no {action} access"
        ))),
    }
}


async fn album_metadata(state: &AppState, album_id: &str) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT COUNT(*), MIN(a.localDateTime), MAX(a.localDateTime), MAX(a.updatedAt)
             FROM album_asset aa JOIN asset a ON a.id = aa.assetId
             WHERE aa.albumId = ?1 AND a.deletedAt IS NULL",
            vec![turso::Value::Text(album_id.to_string())],
        )
        .await?;
    let mut metadata = serde_json::Map::new();
    if let Some(row) = rows.next().await? {
        let count = integer(&row, 0)?;
        metadata.insert("assetCount".to_string(), json!(count));
        if let Some(start) = opt_text(&row, 1)? {
            metadata.insert("startDate".to_string(), json!(start));
        }
        if let Some(end) = opt_text(&row, 2)? {
            metadata.insert("endDate".to_string(), json!(end));
        }
        if let Some(modified) = opt_text(&row, 3)? {
            metadata.insert("lastModifiedAssetTimestamp".to_string(), json!(modified));
        }
    }
    Ok(Value::Object(metadata))
}

async fn album_contributors(state: &AppState, album_id: &str) -> ApiResult<Vec<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT a.ownerId, COUNT(*) FROM album_asset aa JOIN asset a ON a.id = aa.assetId
             WHERE aa.albumId = ?1 AND a.deletedAt IS NULL GROUP BY a.ownerId ORDER BY a.ownerId",
            vec![turso::Value::Text(album_id.to_string())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(json!({
            "userId": text(&row, 0)?,
            "assetCount": integer(&row, 1)?,
        }));
    }
    Ok(out)
}

async fn album_users_json(
    state: &AppState,
    album_id: &str,
    viewer_id: Option<&str>,
) -> ApiResult<Vec<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT userId, role FROM album_user WHERE albumId = ?1",
            vec![turso::Value::Text(album_id.to_string())],
        )
        .await?;
    let mut users = Vec::new();
    while let Some(row) = rows.next().await? {
        let user_id = text(&row, 0)?;
        let role = text(&row, 1)?;
        if let Some(user) = get_user_by_id(state, &user_id, true).await? {
            users.push((role, user));
        }
    }
    users.sort_by(|a, b| {
        let rank = |role: &str, id: &str| -> u8 {
            if role == "owner" {
                0
            } else if Some(id) == viewer_id {
                1
            } else {
                2
            }
        };
        rank(&a.0, &a.1.id)
            .cmp(&rank(&b.0, &b.1.id))
            .then_with(|| a.1.name.cmp(&b.1.name))
    });
    Ok(users
        .into_iter()
        .map(|(role, user)| json!({ "role": role, "user": user.to_user_response() }))
        .collect())
}

pub async fn album_json(
    state: &AppState,
    album_id: &str,
    viewer: Option<&CurrentAuth>,
    include_contributors: bool,
) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, albumName, description, createdAt, updatedAt, albumThumbnailAssetId, isActivityEnabled, isPinned, \"order\" FROM album WHERE id = ?1 AND deletedAt IS NULL",
            vec![turso::Value::Text(album_id.to_string())],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::BadRequest("Album not found".to_string()))?;
    let album_users =
        album_users_json(state, album_id, viewer.map(|auth| auth.user.id.as_str())).await?;
    let mut link_rows = conn
        .query(
            "SELECT COUNT(*) FROM shared_link WHERE albumId = ?1",
            vec![turso::Value::Text(album_id.to_string())],
        )
        .await?;
    let has_shared_link = match link_rows.next().await? {
        Some(row) => integer(&row, 0)? > 0,
        None => false,
    };
    let shared = album_users.len() > 1 || has_shared_link;
    let metadata = album_metadata(state, album_id).await?;
    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), json!(text(&row, 0)?));
    map.insert("albumName".to_string(), json!(text(&row, 1)?));
    map.insert(
        "description".to_string(),
        json!(opt_text(&row, 2)?.unwrap_or_default()),
    );
    map.insert("createdAt".to_string(), json!(text(&row, 3)?));
    map.insert("updatedAt".to_string(), json!(text(&row, 4)?));
    map.insert(
        "albumThumbnailAssetId".to_string(),
        json!(opt_text(&row, 5)?),
    );
    map.insert("shared".to_string(), json!(shared));
    map.insert("albumUsers".to_string(), json!(album_users));
    map.insert("hasSharedLink".to_string(), json!(has_shared_link));
    map.insert("assetCount".to_string(), json!(0));
    map.insert("isActivityEnabled".to_string(), json!(bool_int(&row, 6)?));
    map.insert("isPinned".to_string(), json!(bool_int(&row, 7)?));
    map.insert("order".to_string(), json!(text(&row, 8)?));
    if let Some(obj) = metadata.as_object() {
        for (key, value) in obj {
            map.insert(key.clone(), value.clone());
        }
    }
    if include_contributors && shared {
        map.insert(
            "contributorCounts".to_string(),
            Value::Array(album_contributors(state, album_id).await?),
        );
    }
    Ok(Value::Object(map))
}

pub async fn list_albums(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("album.read")?;
    let query = raw.unwrap_or_default();
    let asset_id = auth::query_param(&query, "assetId");
    let is_owned = parse_bool_query(&query, "isOwned");
    let is_shared = parse_bool_query(&query, "isShared");
    let name = auth::query_param(&query, "name");
    let id_filter = auth::query_param(&query, "id");

    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT a.id,
                    (SELECT role FROM album_user au WHERE au.albumId = a.id AND au.userId = ?1) AS my_role,
                    (SELECT COUNT(*) FROM album_user au WHERE au.albumId = a.id) AS user_count,
                    (SELECT COUNT(*) FROM shared_link sl WHERE sl.albumId = a.id) AS link_count
             FROM album a
             WHERE a.deletedAt IS NULL
               AND EXISTS (SELECT 1 FROM album_user au WHERE au.albumId = a.id AND au.userId = ?1)
               AND NOT EXISTS (
                 SELECT 1 FROM album_user au JOIN user u ON u.id = au.userId
                 WHERE au.albumId = a.id AND au.role = 'owner' AND u.deletedAt IS NOT NULL
               )",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut album_ids = Vec::new();
    while let Some(row) = rows.next().await? {
        let album_id = text(&row, 0)?;
        let role = text(&row, 1)?;
        let user_count = integer(&row, 2)?;
        let link_count = integer(&row, 3)?;
        if let Some(filter_id) = &id_filter {
            if &album_id != filter_id {
                continue;
            }
        }
        if let Some(filter_asset) = &asset_id {
            let mut check = conn
                .query(
                    "SELECT 1 FROM album_asset WHERE albumId = ?1 AND assetId = ?2",
                    vec![
                        turso::Value::Text(album_id.clone()),
                        turso::Value::Text(filter_asset.clone()),
                    ],
                )
                .await?;
            if check.next().await?.is_none() {
                continue;
            }
        } else {
            match is_owned {
                Some(true) if role != "owner" => continue,
                Some(false) if role == "owner" => continue,
                _ => {}
            }
            let shared = user_count > 1 || link_count > 0;
            match is_shared {
                Some(true) if !shared => continue,
                Some(false) if shared => continue,
                _ => {}
            }
        }
        if let Some(filter_name) = &name {
            let mut check = conn
                .query(
                    "SELECT albumName FROM album WHERE id = ?1",
                    vec![turso::Value::Text(album_id.clone())],
                )
                .await?;
            if let Some(row) = check.next().await? {
                if &text(&row, 0)? != filter_name {
                    continue;
                }
            }
        }
        album_ids.push(album_id);
    }
    let mut out = Vec::new();
    for album_id in album_ids {
        out.push(album_json(&state, &album_id, Some(&auth), false).await?);
    }
    Ok(Json(Value::Array(out)))
}

pub async fn statistics(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("album.statistics")?;
    let albums = list_albums_internal(&state, &auth).await?;
    let mut owned = 0;
    let mut shared = 0;
    let mut not_shared = 0;
    for (role, user_count, link_count) in albums {
        let is_shared = user_count > 1 || link_count > 0;
        if role == "owner" {
            owned += 1;
            if !is_shared {
                not_shared += 1;
            }
        }
        if is_shared {
            shared += 1;
        }
    }
    Ok(Json(json!({
        "owned": owned,
        "shared": shared,
        "notShared": not_shared
    })))
}

async fn list_albums_internal(
    state: &AppState,
    auth: &CurrentAuth,
) -> ApiResult<Vec<(String, i64, i64)>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT au.role, (SELECT COUNT(*) FROM album_user x WHERE x.albumId = a.id),
                    (SELECT COUNT(*) FROM shared_link sl WHERE sl.albumId = a.id)
             FROM album a JOIN album_user au ON au.albumId = a.id AND au.userId = ?1
             WHERE a.deletedAt IS NULL
               AND NOT EXISTS (
                 SELECT 1 FROM album_user au2 JOIN user u ON u.id = au2.userId
                 WHERE au2.albumId = a.id AND au2.role = 'owner' AND u.deletedAt IS NOT NULL
               )",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push((text(&row, 0)?, integer(&row, 1)?, integer(&row, 2)?));
    }
    Ok(out)
}

pub async fn get_album(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_album_read(&state, &auth, &id).await?;
    Ok(Json(album_json(&state, &id, Some(&auth), true).await?))
}

pub async fn create_album(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("album.create")?;
    let album_name = body
        .get("albumName")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?
        .to_string();
    let description = body.get("description").and_then(Value::as_str);
    let mut users: Vec<(String, String)> = Vec::new();
    if let Some(items) = body.get("albumUsers").and_then(Value::as_array) {
        for item in items {
            let user_id = item
                .get("userId")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
            if user_id == auth.user.id {
                continue;
            }
            if get_user_by_id(&state, user_id, false).await?.is_none() {
                return Err(ApiError::BadRequest("Invalid user".to_string()));
            }
            let role = item
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("editor")
                .to_string();
            users.push((user_id.to_string(), role));
        }
    }
    let mut asset_ids: Vec<String> = Vec::new();
    if let Some(items) = body.get("assetIds").and_then(Value::as_array) {
        for item in items {
            if let Some(asset_id) = item.as_str() {
                if let Some(asset) = crate::routes_assets::get_asset_row(&state, asset_id).await? {
                    if asset.owner_id == auth.user.id && asset.deleted_at.is_none() {
                        asset_ids.push(asset_id.to_string());
                    }
                }
            }
        }
    }
    let album_id = uuid::Uuid::new_v4().to_string();
    let now = auth::now_iso();
    let thumbnail = asset_ids.first().cloned();
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO album (id, albumName, createdAt, albumThumbnailAssetId, updatedAt, description, deletedAt, isActivityEnabled, isPinned, \"order\", updateId) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 1, 0, 'desc', ?7)",
        vec![
            turso::Value::Text(album_id.clone()),
            turso::Value::Text(album_name),
            turso::Value::Text(now.clone()),
            thumbnail
                .clone()
                .map(turso::Value::Text)
                .unwrap_or(turso::Value::Null),
            turso::Value::Text(now.clone()),
            description
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    for (user_id, role) in std::iter::once((auth.user.id.clone(), "owner".to_string())).chain(users)
    {
        conn.execute(
            "INSERT OR IGNORE INTO album_user (albumId, userId, role, createId, createdAt, updateId, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            vec![
                turso::Value::Text(album_id.clone()),
                turso::Value::Text(user_id),
                turso::Value::Text(role),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(now.clone()),
            ],
        )
        .await?;
    }
    for asset_id in asset_ids {
        conn.execute(
            "INSERT OR IGNORE INTO album_asset (albumId, assetId, createdAt, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?5)",
            vec![
                turso::Value::Text(album_id.clone()),
                turso::Value::Text(asset_id),
                turso::Value::Text(now.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
    }
    let album = album_json(&state, &album_id, Some(&auth), false).await?;
    Ok((StatusCode::CREATED, Json(album)))
}

pub async fn update_album(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    require_album_editor(&state, &auth, &id, "album.update", "album.update").await?;
    let conn = state.db.connect().await?;
    let mut sets = vec!["updatedAt = ?1".to_string()];
    let mut params = vec![turso::Value::Text(auth::now_iso())];
    let mut next = 2;
    if let Some(value) = body.get("albumName").and_then(Value::as_str) {
        sets.push(format!("albumName = ?{next}"));
        params.push(turso::Value::Text(value.to_string()));
        next += 1;
    }
    if let Some(value) = body.get("description") {
        sets.push(format!("description = ?{next}"));
        params.push(
            value
                .as_str()
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
        );
        next += 1;
    }
    if let Some(value) = body.get("albumThumbnailAssetId") {
        if let Some(thumbnail_id) = value.as_str() {
            let mut check = conn
                .query(
                    "SELECT 1 FROM album_asset WHERE albumId = ?1 AND assetId = ?2",
                    vec![
                        turso::Value::Text(id.clone()),
                        turso::Value::Text(thumbnail_id.to_string()),
                    ],
                )
                .await?;
            if check.next().await?.is_none() {
                return Err(ApiError::BadRequest("Invalid album thumbnail".to_string()));
            }
        }
        sets.push(format!("albumThumbnailAssetId = ?{next}"));
        params.push(
            value
                .as_str()
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
        );
        next += 1;
    }
    if let Some(value) = body.get("isActivityEnabled").and_then(Value::as_bool) {
        sets.push(format!("isActivityEnabled = ?{next}"));
        params.push(turso::Value::Integer(i64::from(value)));
        next += 1;
    }
    if let Some(value) = body.get("isPinned").and_then(Value::as_bool) {
        sets.push(format!("isPinned = ?{next}"));
        params.push(turso::Value::Integer(i64::from(value)));
        next += 1;
    }
    if let Some(value) = body.get("order").and_then(Value::as_str) {
        sets.push(format!("\"order\" = ?{next}"));
        params.push(turso::Value::Text(value.to_string()));
        next += 1;
    }
    sets.push(format!("updateId = ?{next}"));
    params.push(turso::Value::Text(uuid::Uuid::new_v4().to_string()));
    next += 1;
    params.push(turso::Value::Text(id.clone()));
    conn.execute(
        format!("UPDATE album SET {} WHERE id = ?{next}", sets.join(", ")),
        params,
    )
    .await?;
    Ok(Json(album_json(&state, &id, Some(&auth), false).await?))
}

pub async fn delete_album(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    require_album_owner(&state, &auth, &id, "album.delete", "album.delete").await?;
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE album SET deletedAt = ?1, updatedAt = ?2 WHERE id = ?3",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(id),
        ],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn add_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    require_album_editor(&state, &auth, &id, "albumAsset.create", "albumAsset.create").await?;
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
    let now = auth::now_iso();
    let mut results = Vec::new();
    let mut first_added: Option<String> = None;
    for asset_id in ids {
        let mut existing = conn
            .query(
                "SELECT 1 FROM album_asset WHERE albumId = ?1 AND assetId = ?2",
                vec![
                    turso::Value::Text(id.clone()),
                    turso::Value::Text(asset_id.clone()),
                ],
            )
            .await?;
        if existing.next().await?.is_some() {
            results.push(json!({ "id": asset_id, "success": false, "error": "duplicate" }));
            continue;
        }
        let Some(asset) = crate::routes_assets::get_asset_row(&state, &asset_id).await? else {
            results.push(json!({ "id": asset_id, "success": false, "error": "not_found" }));
            continue;
        };
        if asset.deleted_at.is_some() || asset.owner_id != auth.user.id {
            results.push(json!({ "id": asset_id, "success": false, "error": "no_permission" }));
            continue;
        }
        conn.execute(
            "INSERT INTO album_asset (albumId, assetId, createdAt, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?5)",
            vec![
                turso::Value::Text(id.clone()),
                turso::Value::Text(asset_id.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
        if first_added.is_none() {
            first_added = Some(asset_id.clone());
        }
        results.push(json!({ "id": asset_id, "success": true }));
    }
    if let Some(first) = first_added {
        conn.execute(
            "UPDATE album SET albumThumbnailAssetId = COALESCE(albumThumbnailAssetId, ?1), updatedAt = ?2 WHERE id = ?3",
            vec![
                turso::Value::Text(first),
                turso::Value::Text(now),
                turso::Value::Text(id),
            ],
        )
        .await?;
    }
    Ok(Json(Value::Array(results)))
}

pub async fn remove_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    require_album_editor(&state, &auth, &id, "albumAsset.delete", "albumAsset.delete").await?;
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
    let now = auth::now_iso();
    let mut results = Vec::new();
    for asset_id in ids {
        let deleted = conn
            .execute(
                "DELETE FROM album_asset WHERE albumId = ?1 AND assetId = ?2",
                vec![
                    turso::Value::Text(id.clone()),
                    turso::Value::Text(asset_id.clone()),
                ],
            )
            .await?;
        if deleted > 0 {
            results.push(json!({ "id": asset_id, "success": true }));
        } else {
            results.push(json!({ "id": asset_id, "success": false, "error": "not_found" }));
        }
    }
    let mut rows = conn
        .query(
            "SELECT albumThumbnailAssetId FROM album WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        if let Some(thumbnail) = opt_text(&row, 0)? {
            let mut check = conn
                .query(
                    "SELECT 1 FROM album_asset WHERE albumId = ?1 AND assetId = ?2",
                    vec![
                        turso::Value::Text(id.clone()),
                        turso::Value::Text(thumbnail),
                    ],
                )
                .await?;
            if check.next().await?.is_none() {
                conn.execute(
                    "UPDATE album SET albumThumbnailAssetId = (SELECT assetId FROM album_asset WHERE albumId = ?1 ORDER BY createdAt LIMIT 1), updatedAt = ?2 WHERE id = ?1",
                    vec![turso::Value::Text(id.clone()), turso::Value::Text(now)],
                )
                .await?;
            }
        }
    }
    Ok(Json(Value::Array(results)))
}

pub async fn add_assets_to_albums(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("albumAsset.create")?;
    let album_ids: Vec<String> = body
        .get("albumIds")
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
    let mut any_added = false;
    for album_id in album_ids {
        let role = album_access_role(&state, &album_id, &auth.user.id).await?;
        if !matches!(role.as_deref(), Some("owner" | "editor")) {
            continue;
        }
        for asset_id in &asset_ids {
            let Some(asset) = crate::routes_assets::get_asset_row(&state, asset_id).await? else {
                continue;
            };
            if asset.owner_id != auth.user.id || asset.deleted_at.is_some() {
                continue;
            }
            let changed = conn
                .execute(
                    "INSERT OR IGNORE INTO album_asset (albumId, assetId, createdAt, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?5)",
                    vec![
                        turso::Value::Text(album_id.clone()),
                        turso::Value::Text(asset_id.clone()),
                        turso::Value::Text(auth::now_iso()),
                        turso::Value::Text(auth::now_iso()),
                        turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    ],
                )
                .await?;
            if changed > 0 {
                any_added = true;
            }
        }
    }
    if any_added {
        Ok(Json(json!({ "success": true })))
    } else {
        Ok(Json(json!({ "success": false, "error": "no_permission" })))
    }
}

pub async fn add_users(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    require_album_owner(&state, &auth, &id, "album.share", "album.share").await?;
    let conn = state.db.connect().await?;
    let now = auth::now_iso();
    if let Some(items) = body.get("albumUsers").and_then(Value::as_array) {
        for item in items {
            let user_id = item
                .get("userId")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
            let role = item.get("role").and_then(Value::as_str).unwrap_or("editor");
            if role == "owner" {
                return Err(ApiError::BadRequest("Cannot add another owner".to_string()));
            }
            if user_id == auth.user.id {
                continue;
            }
            if get_user_by_id(&state, user_id, false).await?.is_none() {
                return Err(ApiError::BadRequest("Invalid user".to_string()));
            }
            let mut existing = conn
                .query(
                    "SELECT 1 FROM album_user WHERE albumId = ?1 AND userId = ?2",
                    vec![
                        turso::Value::Text(id.clone()),
                        turso::Value::Text(user_id.to_string()),
                    ],
                )
                .await?;
            if existing.next().await?.is_some() {
                continue;
            }
            conn.execute(
                "INSERT INTO album_user (albumId, userId, role, createId, createdAt, updateId, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                vec![
                    turso::Value::Text(id.clone()),
                    turso::Value::Text(user_id.to_string()),
                    turso::Value::Text(role.to_string()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(now.clone()),
                ],
            )
            .await?;
        }
    }
    Ok(Json(album_json(&state, &id, Some(&auth), false).await?))
}

pub async fn update_user(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path((id, user_id)): Path<(String, String)>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    let target_role = album_access_role(&state, &id, &user_id).await?;
    if target_role.as_deref() == Some("owner") {
        return Err(ApiError::BadRequest("User is owner".to_string()));
    }
    let role = album_access_role(&state, &id, &auth.user.id).await?;
    if role.as_deref() != Some("owner") {
        return Err(ApiError::BadRequest(
            "Not found or no album.share access".to_string(),
        ));
    }
    if target_role.is_none() {
        return Err(ApiError::BadRequest(
            "Not found or no album.share access".to_string(),
        ));
    }
    let new_role = body
        .get("role")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE album_user SET role = ?1, updatedAt = ?2, updateId = ?3 WHERE albumId = ?4 AND userId = ?5",
        vec![
            turso::Value::Text(new_role.to_string()),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id),
            turso::Value::Text(user_id),
        ],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn remove_user(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path((id, user_id)): Path<(String, String)>,
) -> ApiResult<EmptyResponse> {
    let my_role = album_access_role(&state, &id, &auth.user.id).await?;
    let Some(my_role) = my_role else {
        return Err(ApiError::BadRequest(
            "Not found or no album.read access".to_string(),
        ));
    };
    if auth.user.id != user_id && my_role != "owner" {
        return Err(ApiError::BadRequest(
            "Not found or no album.share access".to_string(),
        ));
    }
    let target_role = album_access_role(&state, &id, &user_id).await?;
    let Some(target_role) = target_role else {
        return Err(ApiError::BadRequest(
            "Album not shared with user".to_string(),
        ));
    };
    let conn = state.db.connect().await?;
    if target_role == "owner" {
        let mut owners = conn
            .query(
                "SELECT COUNT(*) FROM album_user WHERE albumId = ?1 AND role = 'owner'",
                vec![turso::Value::Text(id.clone())],
            )
            .await?;
        let count = match owners.next().await? {
            Some(row) => integer(&row, 0)?,
            None => 0,
        };
        if count <= 1 {
            return Err(ApiError::BadRequest(
                "Cannot remove the last album owner".to_string(),
            ));
        }
    }
    conn.execute(
        "DELETE FROM album_user WHERE albumId = ?1 AND userId = ?2",
        vec![turso::Value::Text(id), turso::Value::Text(user_id)],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn contributions(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_album_read(&state, &auth, &id).await?;
    Ok(Json(Value::Array(album_contributors(&state, &id).await?)))
}

pub async fn map_markers(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_album_read(&state, &auth, &id).await?;
    Ok(Json(json!([])))
}
