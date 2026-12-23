use std::path::Path;

use axum::Json;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{Datelike, Timelike};
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::error::{ApiError, ApiResult};
use crate::extract::ApiJson;
use crate::state::AppState;

async fn asset_readable(
    state: &AppState,
    auth: &CurrentAuth,
    asset_id: &str,
) -> ApiResult<Option<crate::routes_assets::AssetRow>> {
    let Some(asset) = crate::routes_assets::get_asset_row(state, asset_id).await? else {
        return Ok(None);
    };
    if asset.owner_id == auth.user.id {
        return Ok(Some(asset));
    }
    if let Some(link) = &auth.shared_link {
        let conn = state.db.connect().await?;
        let mut rows = if let Some(album_id) = &link.album_id {
            conn.query(
                "SELECT 1 FROM album_asset WHERE albumId = ?1 AND assetId = ?2",
                vec![
                    turso::Value::Text(album_id.clone()),
                    turso::Value::Text(asset_id.to_string()),
                ],
            )
            .await?
        } else {
            conn.query(
                "SELECT 1 FROM shared_link_asset WHERE sharedLinkId = ?1 AND assetId = ?2",
                vec![
                    turso::Value::Text(link.id.clone()),
                    turso::Value::Text(asset_id.to_string()),
                ],
            )
            .await?
        };
        if rows.next().await?.is_some() {
            return Ok(Some(asset));
        }
    }
    Ok(None)
}

async fn collect_asset_ids(
    state: &AppState,
    _auth: &CurrentAuth,
    body: &Value,
) -> ApiResult<Vec<String>> {
    if let Some(asset_ids) = body.get("assetIds").and_then(Value::as_array) {
        return Ok(asset_ids
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect());
    }
    let conn = state.db.connect().await?;
    if let Some(album_id) = body.get("albumId").and_then(Value::as_str) {
        let mut rows = conn
            .query(
                "SELECT assetId FROM album_asset WHERE albumId = ?1 ORDER BY createdAt",
                vec![turso::Value::Text(album_id.to_string())],
            )
            .await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            ids.push(crate::db::text(&row, 0)?);
        }
        return Ok(ids);
    }
    if let Some(user_id) = body.get("userId").and_then(Value::as_str) {
        let mut rows = conn
            .query(
                "SELECT id FROM asset WHERE ownerId = ?1 AND deletedAt IS NULL ORDER BY fileCreatedAt",
                vec![turso::Value::Text(user_id.to_string())],
            )
            .await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            ids.push(crate::db::text(&row, 0)?);
        }
        return Ok(ids);
    }
    Err(ApiError::BadRequest(
        "assetIds, albumId, or userId is required".to_string(),
    ))
}

pub async fn download_info(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("asset.download")?;
    let ids = collect_asset_ids(&state, &auth, &body).await?;
    let limit = body
        .get("archiveSize")
        .and_then(Value::as_i64)
        .unwrap_or(4 * 1024 * 1024 * 1024);
    let mut archives = Vec::new();
    let mut current_ids = Vec::new();
    let mut current_size = 0i64;
    let mut total_size = 0i64;
    for id in ids {
        let Some(asset) = asset_readable(&state, &auth, &id).await? else {
            return Err(ApiError::BadRequest(
                "Not found or no asset.download access".to_string(),
            ));
        };
        let size = tokio::fs::metadata(crate::media_path::resolve_path(&state, &asset.original_path))
            .await
            .map(|metadata| metadata.len() as i64)
            .unwrap_or(0);
        if !current_ids.is_empty() && current_size + size > limit {
            archives.push(json!({ "assetIds": current_ids, "size": current_size }));
            current_ids = Vec::new();
            current_size = 0;
        }
        current_ids.push(id);
        current_size += size;
        total_size += size;
    }
    if !current_ids.is_empty() {
        archives.push(json!({ "assetIds": current_ids, "size": current_size }));
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({ "archives": archives, "totalSize": total_size })),
    ))
}

static CRC_TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
    let mut table = [0u32; 256];
    for index in 0..256u32 {
        let mut value = index;
        for _ in 0..8 {
            value = if value & 1 != 0 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
        }
        table[index as usize] = value;
    }
    table
});

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc = CRC_TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn safe_name(name: &str) -> String {
    let base = name
        .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_")
        .trim()
        .to_string();
    if base.is_empty() {
        "unnamed".to_string()
    } else {
        base
    }
}

fn build_zip(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let now = chrono::Utc::now();
    let time =
        ((now.hour() as u16) << 11) | ((now.minute() as u16) << 5) | ((now.second() as u16) / 2);
    let date = (((now.year() - 1980).max(0) as u16) << 9)
        | ((now.month() as u16) << 5)
        | (now.day() as u16);
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        push_u32(&mut out, 0x0403_4b50);
        push_u16(&mut out, 20);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, time);
        push_u16(&mut out, date);
        push_u32(&mut out, crc);
        push_u32(&mut out, size);
        push_u32(&mut out, size);
        push_u16(&mut out, name_bytes.len() as u16);
        push_u16(&mut out, 0);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        push_u32(&mut central, 0x0201_4b50);
        push_u16(&mut central, 20);
        push_u16(&mut central, 20);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, time);
        push_u16(&mut central, date);
        push_u32(&mut central, crc);
        push_u32(&mut central, size);
        push_u32(&mut central, size);
        push_u16(&mut central, name_bytes.len() as u16);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u32(&mut central, 0);
        push_u32(&mut central, offset);
        central.extend_from_slice(name_bytes);
    }
    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    push_u32(&mut out, 0x0605_4b50);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, entries.len() as u16);
    push_u16(&mut out, entries.len() as u16);
    push_u32(&mut out, central_size);
    push_u32(&mut out, central_offset);
    push_u16(&mut out, 0);
    out
}

pub async fn download_archive(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Response> {
    auth.require_permission("asset.download")?;
    let ids: Vec<String> = body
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
    let mut entries = Vec::new();
    let mut counts = std::collections::HashMap::<String, u32>::new();
    for id in ids {
        let Some(asset) = asset_readable(&state, &auth, &id).await? else {
            return Err(ApiError::BadRequest(
                "Not found or no asset.download access".to_string(),
            ));
        };
        let data = tokio::fs::read(crate::media_path::resolve_path(&state, &asset.original_path))
            .await
            .map_err(|_| ApiError::NotFound("Asset media not found".to_string()))?;
        let original_name = Path::new(&asset.original_file_name);
        let stem = safe_name(
            original_name
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("unnamed"),
        );
        let extension = Path::new(&asset.original_path)
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| format!(".{value}"))
            .unwrap_or_default();
        let count = counts.entry(format!("{stem}{extension}")).or_insert(0);
        let name = if *count == 0 {
            format!("{stem}{extension}")
        } else {
            format!("{stem}+{count}{extension}")
        };
        *count += 1;
        entries.push((name, data));
    }
    let bytes = build_zip(&entries);
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    if let Some(name) = body.get("archiveName").and_then(Value::as_str) {
        if let Ok(value) = header::HeaderValue::from_str(&format!(
            "attachment; filename=\"{}.zip\"",
            safe_name(name)
        )) {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, value);
        }
    }
    Ok(response)
}

#[allow(dead_code)]
fn _unused(_: HeaderMap, _: RawQuery) {
    let _ = auth::now_iso();
}
