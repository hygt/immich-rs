use std::collections::HashSet;

use axum::Json;
use axum::extract::{RawQuery, State};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::db::{opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::extract::ApiJson;
use crate::state::AppState;

fn checksum_filter(value: &str) -> Option<Vec<u8>> {
    if value.len() == 40 && value.chars().all(|character| character.is_ascii_hexdigit()) {
        return hex::decode(value).ok();
    }
    BASE64.decode(value).ok()
}

fn exif_field_filter(asset_value: Option<&str>, filter: Option<&Value>) -> bool {
    match filter {
        None => true,
        Some(Value::Null) => asset_value.is_none(),
        Some(Value::String(expected)) => asset_value == Some(expected.as_str()),
        Some(_) => false,
    }
}

fn strip_shared_link_metadata(asset: &mut Value) {
    if let Some(object) = asset.as_object_mut() {
        for key in [
            "exifInfo",
            "fileCreatedAt",
            "fileModifiedAt",
            "localDateTime",
            "originalPath",
            "originalFileName",
            "originalFilename",
            "ownerId",
            "owner",
            "people",
            "tags",
        ] {
            object.remove(key);
        }
        object.insert("hasMetadata".to_string(), Value::Bool(false));
    }
}

pub async fn search_metadata(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let album_filter = body.get("albumIds").and_then(Value::as_array);
    if auth.shared_link.is_some() && album_filter.is_none_or(|items| items.is_empty()) {
        return Err(ApiError::BadRequest(
            "Shared link access is only allowed in combination with an albumIds filter".to_string(),
        ));
    }
    let conn = state.db.connect().await?;
    let mut allowed_ids: Option<HashSet<String>> = None;
    if let Some(album_ids) = album_filter {
        let mut set = HashSet::new();
        for album_id in album_ids.iter().filter_map(Value::as_str) {
            if let Some(link) = &auth.shared_link {
                if link.album_id.as_deref() != Some(album_id) {
                    continue;
                }
            }
            let mut rows = conn
                .query(
                    "SELECT assetId FROM album_asset WHERE albumId = ?1",
                    vec![turso::Value::Text(album_id.to_string())],
                )
                .await?;
            while let Some(row) = rows.next().await? {
                set.insert(text(&row, 0)?);
            }
        }
        allowed_ids = Some(set);
    }
    let candidate_ids =
        crate::text_index::asset_candidate_ids(&state, &[auth.user.id.clone()], &body).await?;
    if candidate_ids.as_ref().is_some_and(|ids| ids.is_empty()) {
        return Ok(Json(json!({
            "assets": {
                "total": 0,
                "count": 0,
                "items": [],
                "nextPage": null,
                "nextCursor": null,
            }
        })));
    }
    let select_columns = "a.id, a.ownerId, a.type, a.originalPath, a.fileCreatedAt, a.fileModifiedAt, a.isFavorite, a.duration, a.checksum, a.livePhotoVideoId, a.updatedAt, a.createdAt, a.originalFileName, a.thumbhash, a.isOffline, a.libraryId, a.isExternal, a.deletedAt, a.localDateTime, a.stackId, a.duplicateId, a.status, a.updateId, a.visibility, a.width, a.height, a.isEdited, e.make, e.model, e.city, e.state, e.country, e.latitude, e.longitude, e.rating, e.description, e.lensModel, e.fileSizeInByte";
    let mut params = vec![turso::Value::Text(auth.user.id.clone())];
    let mut narrowing = String::new();
    if let Some(ids) = &candidate_ids {
        if ids.len() <= 800 {
            let placeholders = ids
                .iter()
                .map(|id| {
                    params.push(turso::Value::Text(id.clone()));
                    format!("?{}", params.len())
                })
                .collect::<Vec<_>>()
                .join(", ");
            narrowing = format!(" AND a.id IN ({placeholders})");
        }
    }
    let mut rows = conn
        .query(
            &format!(
                "SELECT {select_columns} FROM asset a LEFT JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId = ?1{narrowing}"
            ),
            params,
        )
        .await?;
    let mut assets = Vec::new();
    while let Some(row) = rows.next().await? {
        let asset = crate::routes_assets::AssetRow {
            id: text(&row, 0)?,
            owner_id: text(&row, 1)?,
            asset_type: text(&row, 2)?,
            original_path: text(&row, 3)?,
            file_created_at: text(&row, 4)?,
            file_modified_at: text(&row, 5)?,
            is_favorite: crate::db::bool_int(&row, 6)?,
            duration: crate::db::opt_integer(&row, 7)?,
            checksum: match row.get_value(8)? {
                turso::Value::Blob(value) => value,
                _ => Vec::new(),
            },
            live_photo_video_id: opt_text(&row, 9)?,
            updated_at: text(&row, 10)?,
            created_at: text(&row, 11)?,
            original_file_name: text(&row, 12)?,
            thumbhash: match row.get_value(13)? {
                turso::Value::Blob(value) => Some(value),
                _ => None,
            },
            is_offline: crate::db::bool_int(&row, 14)?,
            library_id: opt_text(&row, 15)?,
            is_external: crate::db::bool_int(&row, 16)?,
            deleted_at: opt_text(&row, 17)?,
            local_date_time: text(&row, 18)?,
            stack_id: opt_text(&row, 19)?,
            duplicate_id: opt_text(&row, 20)?,
            status: text(&row, 21)?,
            update_id: text(&row, 22)?,
            visibility: text(&row, 23)?,
            width: crate::db::opt_integer(&row, 24)?,
            height: crate::db::opt_integer(&row, 25)?,
            is_edited: crate::db::bool_int(&row, 26)?,
        };
        let make = opt_text(&row, 27)?;
        let model = opt_text(&row, 28)?;
        let city = opt_text(&row, 29)?;
        let state_province = opt_text(&row, 30)?;
        let country = opt_text(&row, 31)?;
        let latitude = crate::db::opt_real(&row, 32)?;
        let longitude = crate::db::opt_real(&row, 33)?;
        let rating = crate::db::opt_integer(&row, 34)?;
        let description = opt_text(&row, 35)?;
        let lens_model = opt_text(&row, 36)?;
        let file_size = crate::db::opt_integer(&row, 37)?;
        if let Some(ids) = &allowed_ids {
            if !ids.contains(&asset.id) {
                continue;
            }
        }
        if let Some(id) = body.get("id").and_then(Value::as_str) {
            if asset.id != id {
                continue;
            }
        }
        if let Some(checksum) = body.get("checksum").and_then(Value::as_str) {
            if checksum_filter(checksum).as_deref() != Some(asset.checksum.as_slice()) {
                continue;
            }
        }
        if let Some(is_favorite) = body.get("isFavorite").and_then(Value::as_bool) {
            if asset.is_favorite != is_favorite {
                continue;
            }
        }
        let visibility = body
            .get("visibility")
            .and_then(Value::as_str)
            .unwrap_or("timeline");
        if asset.visibility != visibility {
            continue;
        }
        if let Some(asset_type) = body.get("type").and_then(Value::as_str) {
            if asset.asset_type != asset_type {
                continue;
            }
        }
        if let Some(library_value) = body.get("libraryId") {
            if library_value.is_null() {
                if asset.library_id.is_some() {
                    continue;
                }
            } else if let Some(library_id) = library_value.as_str() {
                if asset.library_id.as_deref() != Some(library_id) {
                    continue;
                }
            }
        }
        if let Some(original_path) = body.get("originalPath").and_then(Value::as_str) {
            if asset.original_path != original_path {
                continue;
            }
        }
        if let Some(original_name) = body.get("originalFileName").and_then(Value::as_str) {
            if !crate::search_core::normalize_for_search(&asset.original_file_name)
                .contains(&crate::search_core::normalize_for_search(original_name))
            {
                continue;
            }
        }
        if let Some(before) = body.get("takenBefore").and_then(Value::as_str) {
            if auth::parse_iso(&asset.file_created_at) >= auth::parse_iso(before) {
                continue;
            }
        }
        if let Some(after) = body.get("takenAfter").and_then(Value::as_str) {
            if auth::parse_iso(&asset.file_created_at) <= auth::parse_iso(after) {
                continue;
            }
        }
        if !exif_field_filter(city.as_deref(), body.get("city")) {
            continue;
        }
        if !exif_field_filter(state_province.as_deref(), body.get("state")) {
            continue;
        }
        if !exif_field_filter(country.as_deref(), body.get("country")) {
            continue;
        }
        if !exif_field_filter(make.as_deref(), body.get("make")) {
            continue;
        }
        if !exif_field_filter(model.as_deref(), body.get("model")) {
            continue;
        }
        let trashed_query =
            body.get("trashedBefore").is_some() || body.get("trashedAfter").is_some();
        if trashed_query {
            let Some(deleted_at) = &asset.deleted_at else {
                continue;
            };
            if let Some(before) = body.get("trashedBefore").and_then(Value::as_str) {
                if auth::parse_iso(deleted_at) >= auth::parse_iso(before) {
                    continue;
                }
            }
            if let Some(after) = body.get("trashedAfter").and_then(Value::as_str) {
                if auth::parse_iso(deleted_at) <= auth::parse_iso(after) {
                    continue;
                }
            }
        } else if asset.deleted_at.is_some() {
            continue;
        }
        if body.get("filter").is_some() {
            let candidate = crate::search_core::SearchCandidate {
                asset: asset.clone(),
                make: make.clone(),
                model: model.clone(),
                city: city.clone(),
                state: state_province.clone(),
                country: country.clone(),
                latitude,
                longitude,
                rating,
                description: description.clone(),
                lens_model: lens_model.clone(),
                file_size,
            };
            if !crate::search_core::candidate_matches(&state, &candidate, &body).await? {
                continue;
            }
        }
        assets.push(asset);
    }
    let order_asc = body.get("order").and_then(Value::as_str) == Some("asc");
    assets.sort_by(|a, b| {
        if order_asc {
            a.file_created_at.cmp(&b.file_created_at)
        } else {
            b.file_created_at.cmp(&a.file_created_at)
        }
    });
    let total = assets.len();
    let size = body
        .get("size")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(250);
    let page = body
        .get("page")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(1)
        .max(1);
    let start = (page - 1).saturating_mul(size);
    let slice = assets
        .into_iter()
        .skip(start)
        .take(size)
        .collect::<Vec<_>>();
    let has_next = start + slice.len() < total;
    let hide_metadata = auth
        .shared_link
        .as_ref()
        .is_some_and(|link| !link.show_exif);
    let mut items = Vec::new();
    for asset in &slice {
        let mut item = crate::routes_assets::asset_json(&state, asset, Some(&auth)).await?;
        if hide_metadata {
            strip_shared_link_metadata(&mut item);
        }
        items.push(item);
    }
    Ok(Json(json!({
        "assets": {
            "total": total,
            "count": items.len(),
            "items": items,
            "nextPage": if has_next { Some((page + 1).to_string()) } else { None },
            "nextCursor": Value::Null,
        }
    })))
}

pub async fn search_random(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id FROM asset WHERE ownerId = ?1 AND deletedAt IS NULL AND visibility = 'timeline' ORDER BY fileCreatedAt DESC",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(text(&row, 0)?);
    }
    drop(rows);
    let size = body
        .get("size")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(1)
        .min(ids.len());
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut chosen = Vec::new();
    let mut pool = ids;
    let mut state_value = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    for _ in 0..size {
        if pool.is_empty() {
            break;
        }
        state_value ^= state_value << 13;
        state_value ^= state_value >> 7;
        state_value ^= state_value << 17;
        let index = (state_value as usize) % pool.len();
        chosen.push(pool.remove(index));
    }
    let mut out = Vec::new();
    for id in chosen {
        if let Some(asset) = crate::routes_assets::get_asset_row(&state, &id).await? {
            out.push(crate::routes_assets::asset_json(&state, &asset, Some(&auth)).await?);
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn search_explore(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let conn = state.db.connect().await?;
    let mut city_rows = conn
        .query(
            "SELECT e.city FROM asset a JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId = ?1 AND a.deletedAt IS NULL AND a.visibility = 'timeline' AND a.type = 'IMAGE' AND e.city IS NOT NULL AND e.city != '' GROUP BY e.city HAVING COUNT(*) >= 5 ORDER BY COUNT(*) DESC, e.city ASC LIMIT 12",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut cities = Vec::new();
    while let Some(row) = city_rows.next().await? {
        cities.push(text(&row, 0)?);
    }
    drop(city_rows);
    let mut city_items = Vec::new();
    for city in cities {
        let mut rows = conn
            .query(
                "SELECT a.id FROM asset a JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId = ?1 AND a.deletedAt IS NULL AND a.visibility = 'timeline' AND a.type = 'IMAGE' AND e.city = ?2 ORDER BY a.fileCreatedAt DESC, a.id DESC LIMIT 1",
                vec![
                    turso::Value::Text(auth.user.id.clone()),
                    turso::Value::Text(city.clone()),
                ],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            continue;
        };
        let id = text(&row, 0)?;
        drop(rows);
        if let Some(asset) = crate::routes_assets::get_asset_row(&state, &id).await? {
            let data = crate::routes_assets::asset_json(&state, &asset, Some(&auth)).await?;
            city_items.push(json!({
                "value": city,
                "data": data,
            }));
        }
    }
    let mut rows = conn
        .query(
            "SELECT id FROM asset WHERE ownerId = ?1 AND deletedAt IS NULL AND visibility = 'timeline' AND type = 'IMAGE' ORDER BY createdAt DESC LIMIT 12",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(text(&row, 0)?);
    }
    drop(rows);
    let mut recent_items = Vec::new();
    for id in ids {
        if let Some(asset) = crate::routes_assets::get_asset_row(&state, &id).await? {
            let data = crate::routes_assets::asset_json(&state, &asset, Some(&auth)).await?;
            recent_items.push(json!({
                "value": asset.created_at,
                "data": data,
            }));
        }
    }
    Ok(Json(json!([
        { "fieldName": "exifInfo.city", "items": city_items },
        { "fieldName": "createdAt", "items": recent_items },
    ])))
}

pub async fn search_places(
    State(_state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let query = raw.unwrap_or_default();
    let name = auth::query_param(&query, "name").unwrap_or_default();
    let places = crate::geodata::search_places(&name);
    Ok(Json(json!(places)))
}

pub async fn search_cities(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT a.id, e.city FROM asset a JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId = ?1 AND a.deletedAt IS NULL AND e.city IS NOT NULL AND e.city != '' ORDER BY a.createdAt",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        let city = text(&row, 1)?;
        if seen.insert(city) {
            ids.push(text(&row, 0)?);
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

pub async fn search_suggestions(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let query = raw.unwrap_or_default();
    let suggestion_type = auth::query_param(&query, "type").unwrap_or_default();
    let include_null = auth::query_param(&query, "includeNull")
        .map(|value| value == "true" || value == "1")
        .unwrap_or(false);
    let column = match suggestion_type.as_str() {
        "country" => "e.country",
        "state" => "e.state",
        "city" => "e.city",
        "camera-make" => "e.make",
        "camera-model" => "e.model",
        "camera-lens-model" => "e.lensModel",
        _ => return Ok(Json(json!([]))),
    };
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            &format!(
                "SELECT DISTINCT {column} FROM asset a JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId = ?1 AND a.deletedAt IS NULL AND {column} IS NOT NULL AND {column} != ''"
            ),
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    let mut values = Vec::new();
    while let Some(row) = rows.next().await? {
        values.push(text(&row, 0)?);
    }
    values.sort_by(|left, right| {
        crate::geodata::sort_key(left).cmp(&crate::geodata::sort_key(right))
    });
    let mut out: Vec<Value> = values.into_iter().map(Value::String).collect();
    if include_null {
        out.push(Value::Null);
    }
    Ok(Json(Value::Array(out)))
}

pub async fn search_person(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("person.read")?;
    let query = raw.unwrap_or_default();
    let name = auth::query_param(&query, "name")
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let with_hidden = auth::query_param(&query, "withHidden")
        .map(|value| value == "true" || value == "1")
        .unwrap_or(false);
    let conn = state.db.connect().await?;
    let candidate_ids =
        crate::text_index::person_candidate_ids(&conn, &auth.user.id, &name).await?;
    if candidate_ids.as_ref().is_some_and(|ids| ids.is_empty()) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let mut params = vec![turso::Value::Text(auth.user.id.clone())];
    let mut narrowing = String::new();
    if let Some(ids) = &candidate_ids {
        if ids.len() <= 800 {
            let placeholders = ids
                .iter()
                .map(|id| {
                    params.push(turso::Value::Text(id.clone()));
                    format!("?{}", params.len())
                })
                .collect::<Vec<_>>()
                .join(", ");
            narrowing = format!(" AND personGroupId IN ({placeholders})");
        }
    }
    let mut rows = conn
        .query(
            &format!(
                "SELECT personGroupId, name, birthDate, thumbnailPath, isHidden, isFavorite, color, updatedAt FROM person WHERE ownerId = ?1{narrowing}"
            ),
            params,
        )
        .await?;
    let needle = crate::search_core::normalize_for_search(&name);
    let mut matches = Vec::new();
    while let Some(row) = rows.next().await? {
        let is_hidden = crate::db::bool_int(&row, 4)?;
        if is_hidden && !with_hidden {
            continue;
        }
        let person_name = crate::db::text(&row, 1)?;
        let candidate = crate::search_core::normalize_for_search(&person_name);
        if candidate.contains(&needle) {
            let score = if candidate == needle {
                0
            } else if candidate.starts_with(&needle) {
                1
            } else {
                2
            };
            matches.push((
                score,
                person_name.len(),
                crate::routes_faces::person_json_from_row(&row, 0)?,
            ));
        }
    }
    matches.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    let out = matches
        .into_iter()
        .take(100)
        .map(|(_, _, value)| value)
        .collect::<Vec<_>>();
    Ok(Json(Value::Array(out)))
}

pub async fn search_statistics(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.statistics")?;
    let total = crate::search_core::count_matching(&state, &auth, &body).await?;
    Ok(Json(json!({ "total": total })))
}

pub async fn search_smart(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let config = crate::ml::runtime_config(&state).await?;
    if !config.smart_search_enabled {
        return Err(ApiError::BadRequest(
            "Smart search is not enabled".to_string(),
        ));
    }
    let album_filter_present = body
        .get("albumIds")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
        || body.pointer("/filter/albumIds").is_some();
    if auth.shared_link.is_some() && !album_filter_present {
        return Err(ApiError::BadRequest(
            "Shared link access is only allowed in combination with an albumIds filter".to_string(),
        ));
    }
    let new_shape = body.get("filter").is_some()
        || body.get("orderBy").is_some()
        || body.get("cursor").is_some();
    let embedding = if let Some(query) = body.get("query").and_then(Value::as_str) {
        let engine = state.ml.clone();
        let model = config.clip_model.clone();
        let text = query.to_string();
        let language = body
            .get("language")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        tokio::task::spawn_blocking(move || engine.encode_text(&model, &text, language.as_deref()))
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?
            .map_err(|error| ApiError::Internal(format!("Smart search failed: {error:#}")))?
    } else if let Some(asset_id) = body.get("queryAssetId").and_then(Value::as_str) {
        let visibility = body.get("visibility").and_then(Value::as_str);
        let user_ids = crate::search_core::search_user_ids(&state, &auth, visibility).await?;
        let Some(asset) = crate::routes_assets::get_asset_row(&state, asset_id).await? else {
            return Err(ApiError::BadRequest(
                "Not found or no asset.read access".to_string(),
            ));
        };
        if !user_ids.contains(&asset.owner_id) {
            return Err(ApiError::BadRequest(
                "Not found or no asset.read access".to_string(),
            ));
        }
        let conn = state.db.connect().await?;
        let mut rows = conn
            .query(
                "SELECT embedding FROM smart_search WHERE assetId = ?1",
                vec![turso::Value::Text(asset_id.to_string())],
            )
            .await?;
        let embedding = match rows.next().await? {
            Some(row) => match row.get_value(0)? {
                turso::Value::Blob(bytes) => Some(crate::ml::blob_to_embedding(&bytes)),
                _ => None,
            },
            None => None,
        };
        embedding
            .ok_or_else(|| ApiError::BadRequest(format!("Asset {asset_id} has no embedding")))?
    } else {
        return Err(ApiError::BadRequest(
            "Either `query` or `queryAssetId` must be set".to_string(),
        ));
    };
    let visibility = body.get("visibility").and_then(Value::as_str);
    let user_ids = crate::search_core::search_user_ids(&state, &auth, visibility).await?;
    let cursor_distance = if new_shape {
        body.get("cursor")
            .and_then(Value::as_str)
            .map(crate::search_core::decode_smart_cursor)
            .transpose()?
    } else {
        None
    };
    let size = body
        .get("size")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(100)
        .clamp(1, 1000);
    let indexed_scored = if new_shape {
        let total_indexed =
            crate::vector_index::indexed_count(&state, "smart_search", &user_ids).await?;
        if let Some(total_indexed) = total_indexed {
            let simple_keys = [
                "query",
                "queryAssetId",
                "size",
                "page",
                "order",
                "language",
                "visibility",
                "orderBy",
                "cursor",
            ];
            let has_filters = body
                .as_object()
                .map(|object| {
                    object
                        .keys()
                        .any(|key| !simple_keys.contains(&key.as_str()))
                })
                .unwrap_or(false);
            let exhaustive = has_filters || cursor_distance.is_some();
            let limit = if exhaustive {
                total_indexed.max(size.saturating_add(1))
            } else {
                size.saturating_add(1)
            };
            let hits = crate::vector_index::search(
                &state,
                "smart_search",
                &user_ids,
                &embedding,
                limit,
                exhaustive,
            )
            .await?;
            if let Some(hits) = hits {
                let ids: Vec<String> = hits.iter().map(|hit| hit.id.clone()).collect();
                let candidates = crate::search_core::load_candidates_by_ids(&state, &ids).await?;
                let mut scored = Vec::new();
                for hit in hits {
                    if let Some(cursor) = cursor_distance {
                        if hit.distance <= cursor {
                            continue;
                        }
                    }
                    let Some(candidate) = candidates.get(&hit.id) else {
                        continue;
                    };
                    if !crate::search_core::candidate_matches(&state, candidate, &body).await? {
                        continue;
                    }
                    scored.push((hit.distance, candidate.clone()));
                }
                Some(scored)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let mut scored = if let Some(scored) = indexed_scored {
        scored
    } else {
        let candidate_ids =
            crate::text_index::asset_candidate_ids(&state, &user_ids, &body).await?;
        let candidates = crate::search_core::load_candidates_filtered(
            &state,
            &user_ids,
            true,
            candidate_ids.as_ref(),
        )
        .await?;
        let mut scored = Vec::new();
        for (candidate, candidate_embedding) in candidates {
            let Some(candidate_embedding) = candidate_embedding else {
                continue;
            };
            if !crate::search_core::candidate_matches(&state, &candidate, &body).await? {
                continue;
            }
            let distance = crate::ml::cosine_distance(&embedding, &candidate_embedding);
            if let Some(cursor) = cursor_distance {
                if distance <= cursor {
                    continue;
                }
            }
            scored.push((distance, candidate));
        }
        scored
    };
    scored.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.1.asset.id.cmp(&right.1.asset.id))
    });
    let mut next_page: Value = Value::Null;
    let mut next_cursor: Value = Value::Null;
    let slice: Vec<(f32, crate::search_core::SearchCandidate)> = if new_shape {
        let has_next = scored.len() > size;
        let mut slice = scored.into_iter().take(size).collect::<Vec<_>>();
        if has_next {
            if let Some((distance, _)) = slice.last() {
                next_cursor = Value::String(crate::search_core::encode_smart_cursor(*distance));
            }
        }
        if slice.len() > size {
            slice.truncate(size);
        }
        slice
    } else {
        let page = body
            .get("page")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .unwrap_or(1)
            .max(1);
        let total = scored.len();
        let start = (page - 1).saturating_mul(size);
        let slice = scored
            .into_iter()
            .skip(start)
            .take(size)
            .collect::<Vec<_>>();
        if start + slice.len() < total {
            next_page = Value::String((page + 1).to_string());
        }
        slice
    };
    let hide_metadata = auth
        .shared_link
        .as_ref()
        .is_some_and(|link| !link.show_exif);
    let mut items = Vec::new();
    for (_, candidate) in &slice {
        let mut item =
            crate::routes_assets::asset_json(&state, &candidate.asset, Some(&auth)).await?;
        if hide_metadata {
            strip_shared_link_metadata(&mut item);
        }
        items.push(item);
    }
    Ok(Json(json!({
        "assets": {
            "count": items.len(),
            "items": items,
            "nextPage": next_page,
            "nextCursor": next_cursor,
        }
    })))
}

pub async fn search_large_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let query = raw.unwrap_or_default();
    let body = query_body(&query);
    let visibility = body.get("visibility").and_then(Value::as_str);
    let user_ids = crate::search_core::search_user_ids(&state, &auth, visibility).await?;
    let candidate_ids = crate::text_index::asset_candidate_ids(&state, &user_ids, &body).await?;
    let candidates = crate::search_core::load_candidates_filtered(
        &state,
        &user_ids,
        false,
        candidate_ids.as_ref(),
    )
    .await?;
    let min_file_size = body
        .get("minFileSize")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let size = body
        .get("size")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(250)
        .clamp(1, 1000);
    let mut matching = Vec::new();
    for (candidate, _) in candidates {
        if !crate::search_core::candidate_matches(&state, &candidate, &body).await? {
            continue;
        }
        if let Some(filter) = body.get("visibility") {
            let _ = filter;
        }
        let file_size = candidate.file_size.unwrap_or(0);
        if (file_size as f64) <= min_file_size {
            continue;
        }
        if visibility != Some("hidden") && candidate.asset.visibility == "hidden" {
            continue;
        }
        matching.push((file_size, candidate));
    }
    matching.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.asset.id.cmp(&right.1.asset.id))
    });
    let mut out = Vec::new();
    for (_, candidate) in matching.into_iter().take(size) {
        out.push(crate::routes_assets::asset_json(&state, &candidate.asset, Some(&auth)).await?);
    }
    Ok(Json(Value::Array(out)))
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let high = (bytes[index + 1] as char).to_digit(16);
                let low = (bytes[index + 2] as char).to_digit(16);
                if let (Some(high), Some(low)) = (high, low) {
                    out.push((high * 16 + low) as u8);
                    index += 3;
                } else {
                    out.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn query_body(query: &str) -> Value {
    let mut map = serde_json::Map::new();
    let array_fields = ["albumIds", "personIds", "tagIds"];
    let bool_fields = [
        "isEncoded",
        "isFavorite",
        "isMotion",
        "isOffline",
        "isNotInAlbum",
        "withDeleted",
        "withExif",
        "withStacked",
    ];
    let number_fields = ["size", "minFileSize", "rating"];
    let nullable_fields = [
        "city",
        "state",
        "country",
        "make",
        "model",
        "lensModel",
        "rating",
        "libraryId",
    ];
    for pair in query.split('&').filter(|item| !item.is_empty()) {
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(raw_key);
        let value = percent_decode(raw_value);
        let parsed = if bool_fields.contains(&key.as_str()) {
            Value::Bool(value == "true" || value == "1")
        } else if number_fields.contains(&key.as_str()) && !value.is_empty() {
            value
                .parse::<f64>()
                .ok()
                .map(|number| {
                    if number.fract() == 0.0 {
                        json!(number as i64)
                    } else {
                        json!(number)
                    }
                })
                .unwrap_or(Value::Null)
        } else if nullable_fields.contains(&key.as_str()) && (value.is_empty() || value == "null") {
            Value::Null
        } else {
            Value::String(value)
        };
        if array_fields.contains(&key.as_str()) {
            match map.get_mut(&key) {
                Some(Value::Array(items)) => items.push(parsed),
                _ => {
                    map.insert(key, Value::Array(vec![parsed]));
                }
            }
        } else {
            map.insert(key, parsed);
        }
    }
    Value::Object(map)
}

#[allow(dead_code)]
fn _unused() -> ApiError {
    ApiError::BadRequest(String::new())
}
