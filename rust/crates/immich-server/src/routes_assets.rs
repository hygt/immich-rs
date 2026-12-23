use std::path::Path;

use nom_exif::{MediaParser, MediaSource, TrackInfoTag};

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, Path as AxumPath, Query, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::auth::{self, CurrentAuth, get_user_by_id};
use crate::db::{bool_int, integer, opt_integer, opt_real, opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

pub(crate) fn extension(filename: &str) -> String {
    Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{}", value.to_ascii_lowercase()))
        .unwrap_or_default()
}

pub fn mime_for(filename: &str) -> &'static str {
    match extension(filename).as_str() {
        ".jpg" | ".jpeg" | ".jfif" | ".jpe" | ".insp" | ".mpo" => "image/jpeg",
        ".png" => "image/png",
        ".webp" => "image/webp",
        ".gif" => "image/gif",
        ".bmp" => "image/bmp",
        ".avif" => "image/avif",
        ".heic" | ".heif" | ".hif" => "image/heic",
        ".jxl" => "image/jxl",
        ".tif" | ".tiff" => "image/tiff",
        ".svg" => "image/svg+xml",
        ".nef" | ".nrw" | ".arw" | ".srf" | ".sr2" | ".cr2" | ".cr3" | ".crw" | ".dng" | ".raf"
        | ".rw2" | ".orf" | ".pef" | ".srw" | ".iiq" | ".3fr" | ".fff" | ".x3f" => "image/x-raw",
        ".mp4" | ".insv" => "video/mp4",
        ".mov" => "video/quicktime",
        ".mkv" => "video/x-matroska",
        ".webm" => "video/webm",
        ".avi" => "video/x-msvideo",
        ".m4v" => "video/x-m4v",
        ".3gp" | ".3gpp" => "video/3gpp",
        ".mpg" | ".mpeg" | ".mpe" => "video/mpeg",
        ".ts" | ".m2ts" | ".m2t" | ".mts" => "video/mp2t",
        ".wmv" => "video/x-ms-wmv",
        ".xmp" => "application/xml",
        _ => "application/octet-stream",
    }
}

pub(crate) fn asset_type_for(filename: &str) -> &'static str {
    let mime = mime_for(filename);
    if mime.starts_with("image/") {
        "IMAGE"
    } else if mime.starts_with("video/") || mime == "application/mxf" {
        "VIDEO"
    } else {
        "OTHER"
    }
}

pub(crate) fn is_supported_media(filename: &str) -> bool {
    let mime = mime_for(filename);
    mime.starts_with("image/") || mime.starts_with("video/") || mime == "application/mxf"
}

#[derive(Clone)]
pub struct AssetRow {
    pub id: String,
    pub owner_id: String,
    pub asset_type: String,
    pub original_path: String,
    pub file_created_at: String,
    pub file_modified_at: String,
    pub is_favorite: bool,
    pub duration: Option<i64>,
    pub checksum: Vec<u8>,
    pub live_photo_video_id: Option<String>,
    pub updated_at: String,
    pub created_at: String,
    pub original_file_name: String,
    pub thumbhash: Option<Vec<u8>>,
    pub is_offline: bool,
    pub library_id: Option<String>,
    pub is_external: bool,
    pub deleted_at: Option<String>,
    pub local_date_time: String,
    pub stack_id: Option<String>,
    pub duplicate_id: Option<String>,
    pub status: String,
    pub update_id: String,
    pub visibility: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub is_edited: bool,
}

const ASSET_COLUMNS: &str = "id, ownerId, type, originalPath, fileCreatedAt, fileModifiedAt, isFavorite, duration, checksum, livePhotoVideoId, updatedAt, createdAt, originalFileName, thumbhash, isOffline, libraryId, isExternal, deletedAt, localDateTime, stackId, duplicateId, status, updateId, visibility, width, height, isEdited";

impl AssetRow {
    pub(crate) fn from_row(row: &turso::Row) -> ApiResult<Self> {
        let checksum = match row.get_value(8)? {
            turso::Value::Blob(value) => value,
            _ => Vec::new(),
        };
        let thumbhash = match row.get_value(13)? {
            turso::Value::Blob(value) => Some(value),
            _ => None,
        };
        Ok(Self {
            id: text(row, 0)?,
            owner_id: text(row, 1)?,
            asset_type: text(row, 2)?,
            original_path: text(row, 3)?,
            file_created_at: text(row, 4)?,
            file_modified_at: text(row, 5)?,
            is_favorite: bool_int(row, 6)?,
            duration: opt_integer(row, 7)?,
            checksum,
            live_photo_video_id: opt_text(row, 9)?,
            updated_at: text(row, 10)?,
            created_at: text(row, 11)?,
            original_file_name: text(row, 12)?,
            thumbhash,
            is_offline: bool_int(row, 14)?,
            library_id: opt_text(row, 15)?,
            is_external: bool_int(row, 16)?,
            deleted_at: opt_text(row, 17)?,
            local_date_time: text(row, 18)?,
            stack_id: opt_text(row, 19)?,
            duplicate_id: opt_text(row, 20)?,
            status: text(row, 21)?,
            update_id: text(row, 22)?,
            visibility: text(row, 23)?,
            width: opt_integer(row, 24)?,
            height: opt_integer(row, 25)?,
            is_edited: bool_int(row, 26)?,
        })
    }
}

pub(crate) fn resolve_asset_path(state: &AppState, asset: &AssetRow) -> std::path::PathBuf {
    crate::media_path::resolve_path(state, &asset.original_path)
}

pub async fn get_asset_row(state: &AppState, id: &str) -> ApiResult<Option<AssetRow>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            format!("SELECT {ASSET_COLUMNS} FROM asset WHERE id = ?1"),
            vec![turso::Value::Text(id.to_string())],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(AssetRow::from_row(&row)?)),
        None => Ok(None),
    }
}

fn empty_exif() -> Value {
    json!({
        "make": null, "model": null, "exifImageWidth": null, "exifImageHeight": null,
        "fileSizeInByte": null, "orientation": null, "dateTimeOriginal": null, "modifyDate": null,
        "lensModel": null, "fNumber": null, "focalLength": null, "iso": null, "latitude": null,
        "longitude": null, "city": null, "state": null, "country": null, "description": "",
        "fps": null, "exposureTime": null, "livePhotoCID": null, "timeZone": null,
        "projectionType": null, "profileDescription": null, "colorspace": null,
        "bitsPerSample": null, "autoStackId": null, "rating": null, "tags": null
    })
}

async fn fetch_exif_json(state: &AppState, asset_id: &str) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT make, model, exifImageWidth, exifImageHeight, fileSizeInByte, orientation, dateTimeOriginal, modifyDate, lensModel, fNumber, focalLength, iso, latitude, longitude, city, state, country, description, fps, exposureTime, livePhotoCID, timeZone, projectionType, profileDescription, colorspace, bitsPerSample, autoStackId, rating, tags FROM asset_exif WHERE assetId = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(empty_exif());
    };
    let rating = opt_integer(&row, 27)?;
    Ok(json!({
        "make": opt_text(&row, 0)?,
        "model": opt_text(&row, 1)?,
        "exifImageWidth": opt_integer(&row, 2)?,
        "exifImageHeight": opt_integer(&row, 3)?,
        "fileSizeInByte": opt_integer(&row, 4)?,
        "orientation": opt_text(&row, 5)?,
        "dateTimeOriginal": opt_text(&row, 6)?,
        "modifyDate": opt_text(&row, 7)?,
        "lensModel": opt_text(&row, 8)?,
        "fNumber": opt_real(&row, 9)?,
        "focalLength": opt_real(&row, 10)?,
        "iso": opt_integer(&row, 11)?,
        "latitude": opt_real(&row, 12)?,
        "longitude": opt_real(&row, 13)?,
        "city": opt_text(&row, 14)?,
        "state": opt_text(&row, 15)?,
        "country": opt_text(&row, 16)?,
        "description": text(&row, 17)?,
        "fps": opt_real(&row, 18)?,
        "exposureTime": opt_text(&row, 19)?,
        "livePhotoCID": opt_text(&row, 20)?,
        "timeZone": opt_text(&row, 21)?,
        "projectionType": opt_text(&row, 22)?,
        "profileDescription": opt_text(&row, 23)?,
        "colorspace": opt_text(&row, 24)?,
        "bitsPerSample": opt_integer(&row, 25)?,
        "autoStackId": opt_text(&row, 26)?,
        "rating": rating,
        "tags": opt_text(&row, 28)?.and_then(|value| serde_json::from_str::<Value>(&value).ok()),
    }))
}

async fn tags_for_asset(state: &AppState, asset_id: &str) -> ApiResult<Vec<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT t.id, t.value, t.color, t.parentId, t.createdAt, t.updatedAt FROM tag t JOIN tag_asset ta ON ta.tagId = t.id WHERE ta.assetId = ?1 ORDER BY t.value",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let value = text(&row, 1)?;
        let name = value.rsplit('/').next().unwrap_or(&value).to_string();
        out.push(json!({
            "id": text(&row, 0)?,
            "name": name,
            "value": value,
            "color": opt_text(&row, 2)?,
            "parentId": opt_text(&row, 3)?,
            "createdAt": text(&row, 4)?,
            "updatedAt": text(&row, 5)?,
        }));
    }
    Ok(out)
}

async fn people_for_asset(
    state: &AppState,
    asset_id: &str,
    owner_id: &str,
) -> ApiResult<Vec<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT DISTINCT p.personGroupId, p.name, p.thumbnailPath, p.isHidden, p.birthDate, p.isFavorite, p.updatedAt, p.color
             FROM asset_face af JOIN person p ON p.personGroupId = af.personGroupId
             WHERE af.assetId = ?1 AND af.deletedAt IS NULL AND af.isVisible = 1 AND p.ownerId = ?2",
            vec![
                turso::Value::Text(asset_id.to_string()),
                turso::Value::Text(owner_id.to_string()),
            ],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let mut person = json!({
            "id": text(&row, 0)?,
            "name": text(&row, 1)?,
            "thumbnailPath": text(&row, 2)?,
            "isHidden": bool_int(&row, 3)?,
            "birthDate": opt_text(&row, 4)?,
            "isFavorite": bool_int(&row, 5)?,
            "updatedAt": opt_text(&row, 6)?,
            "otherPeople": [],
            "sharedBy": [],
            "sharedWith": [],
        });
        if let Some(color) = opt_text(&row, 7)? {
            if let Some(object) = person.as_object_mut() {
                object.insert("color".to_string(), Value::String(color));
            }
        }
        out.push(person);
    }
    Ok(out)
}

async fn stack_for_asset(state: &AppState, stack_id: &str) -> ApiResult<Option<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT s.id, s.primaryAssetId, (SELECT COUNT(*) FROM asset a WHERE a.stackId = s.id AND a.deletedAt IS NULL) FROM stack s WHERE s.id = ?1",
            vec![turso::Value::Text(stack_id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(Some(json!({
        "id": text(&row, 0)?,
        "primaryAssetId": text(&row, 1)?,
        "assetCount": integer(&row, 2)?,
    })))
}

pub async fn asset_json(
    state: &AppState,
    asset: &AssetRow,
    viewer: Option<&CurrentAuth>,
) -> ApiResult<Value> {
    let owner = get_user_by_id(state, &asset.owner_id, true).await?;
    let exif = fetch_exif_json(state, &asset.id).await?;
    let tags = tags_for_asset(state, &asset.id).await?;
    let people = people_for_asset(state, &asset.id, &asset.owner_id).await?;
    let stack = match &asset.stack_id {
        Some(stack_id) => stack_for_asset(state, stack_id).await?,
        None => None,
    };
    let is_favorite = viewer
        .filter(|auth| auth.shared_link.is_none())
        .map(|auth| auth.user.id == asset.owner_id)
        .unwrap_or(false)
        && asset.is_favorite;
    let mut map = json!({
        "id": asset.id,
        "createdAt": asset.created_at,
        "ownerId": asset.owner_id,
        "owner": owner.as_ref().map(|owner| owner.to_user_response()),
        "libraryId": asset.library_id,
        "type": asset.asset_type,
        "originalPath": asset.original_path,
        "originalFileName": asset.original_file_name,
        "originalMimeType": mime_for(&asset.original_file_name),
        "thumbhash": asset.thumbhash.as_ref().map(|bytes| BASE64.encode(bytes)),
        "fileCreatedAt": asset.file_created_at,
        "fileModifiedAt": asset.file_modified_at,
        "localDateTime": asset.local_date_time,
        "updatedAt": asset.updated_at,
        "isFavorite": is_favorite,
        "isArchived": asset.visibility == "archive",
        "isTrashed": asset.deleted_at.is_some(),
        "visibility": asset.visibility,
        "duration": asset.duration,
        "exifInfo": exif,
        "livePhotoVideoId": asset.live_photo_video_id,
        "tags": tags,
        "people": if viewer.map(|auth| auth.shared_link.is_some()).unwrap_or(false) { Vec::<Value>::new() } else { people },
        "checksum": BASE64.encode(&asset.checksum),
        "stack": stack,
        "isOffline": asset.is_offline,
        "hasMetadata": true,
        "duplicateId": asset.duplicate_id,
        "width": asset.width,
        "height": asset.height,
        "isEdited": asset.is_edited,
    });
    if let Some(object) = map.as_object_mut() {
        object.insert("stack".to_string(), stack.unwrap_or(Value::Null));
    }
    Ok(map)
}

async fn require_asset_read(state: &AppState, auth: &CurrentAuth, id: &str) -> ApiResult<AssetRow> {
    auth.require_permission("asset.read")?;
    let asset = get_asset_row(state, id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Not found or no asset.read access".to_string()))?;
    if let Some(link) = &auth.shared_link {
        if asset.owner_id != auth.user.id {
            return Err(ApiError::BadRequest(
                "Not found or no asset.read access".to_string(),
            ));
        }
        let conn = state.db.connect().await?;
        let mut rows = if let Some(album_id) = &link.album_id {
            conn.query(
                "SELECT 1 FROM album_asset WHERE albumId = ?1 AND assetId = ?2",
                vec![
                    turso::Value::Text(album_id.clone()),
                    turso::Value::Text(id.to_string()),
                ],
            )
            .await?
        } else {
            conn.query(
                "SELECT 1 FROM shared_link_asset WHERE sharedLinkId = ?1 AND assetId = ?2",
                vec![
                    turso::Value::Text(link.id.clone()),
                    turso::Value::Text(id.to_string()),
                ],
            )
            .await?
        };
        if rows.next().await?.is_some() {
            return Ok(asset);
        }
        return Err(ApiError::BadRequest(
            "Not found or no asset.read access".to_string(),
        ));
    }
    if asset.owner_id == auth.user.id {
        return Ok(asset);
    }
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT 1 FROM partner WHERE sharedById = ?1 AND sharedWithId = ?2",
            vec![
                turso::Value::Text(asset.owner_id.clone()),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    if rows.next().await?.is_some() && asset.visibility == "timeline" && asset.deleted_at.is_none()
    {
        return Ok(asset);
    }
    Err(ApiError::BadRequest(
        "Not found or no asset.read access".to_string(),
    ))
}

async fn require_asset_owner(
    state: &AppState,
    auth: &CurrentAuth,
    id: &str,
    permission: &str,
    action: &str,
) -> ApiResult<AssetRow> {
    auth.require_permission(permission)?;
    let asset = get_asset_row(state, id)
        .await?
        .ok_or_else(|| ApiError::BadRequest(format!("Not found or no {action} access")))?;
    if asset.owner_id != auth.user.id {
        return Err(ApiError::BadRequest(format!(
            "Not found or no {action} access"
        )));
    }
    Ok(asset)
}

pub async fn upload_asset(
    State(state): State<AppState>,
    auth: CurrentAuth,
    mut multipart: Multipart,
) -> ApiResult<Response> {
    auth.require_permission("asset.upload")?;
    let mut asset_bytes: Option<Vec<u8>> = None;
    let mut sidecar_bytes: Option<Vec<u8>> = None;
    let mut asset_file_name: Option<String> = None;
    let mut fields = std::collections::HashMap::<String, String>::new();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::BadRequest(format!("Invalid multipart form: {error}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        let file_name = field.file_name().map(ToString::to_string);
        if name == "assetData" && file_name.is_some() {
            asset_file_name = file_name;
            asset_bytes = Some(
                field
                    .bytes()
                    .await
                    .map_err(|error| ApiError::BadRequest(format!("Unable to read file: {error}")))?
                    .to_vec(),
            );
        } else if name == "sidecarData" && file_name.is_some() {
            sidecar_bytes = Some(
                field
                    .bytes()
                    .await
                    .map_err(|error| {
                        ApiError::BadRequest(format!("Unable to read sidecar: {error}"))
                    })?
                    .to_vec(),
            );
        } else {
            let value = field.text().await.unwrap_or_default();
            fields.insert(name, value);
        }
    }

    let bytes = asset_bytes
        .filter(|bytes| !bytes.is_empty())
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let mut file_created_at = fields
        .get("fileCreatedAt")
        .cloned()
        .or_else(|| fields.get("file-created-at").cloned())
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let file_modified_at = fields
        .get("fileModifiedAt")
        .cloned()
        .or_else(|| fields.get("file-modified-at").cloned())
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let original_file_name = fields
        .get("filename")
        .cloned()
        .or(asset_file_name)
        .unwrap_or_else(|| "upload".to_string());
    if !is_supported_media(&original_file_name) {
        return Err(ApiError::BadRequest(format!(
            "Unsupported file type {original_file_name}"
        )));
    }
    let is_favorite = fields
        .get("isFavorite")
        .or_else(|| fields.get("is-favorite"))
        .map(|value| value == "true" || value == "1")
        .unwrap_or(false);
    let visibility = fields
        .get("visibility")
        .cloned()
        .unwrap_or_else(|| "timeline".to_string());
    let mut duration = fields
        .get("duration")
        .and_then(|value| value.parse::<i64>().ok());
    let live_photo_video_id = fields
        .get("livePhotoVideoId")
        .filter(|value| !value.is_empty())
        .cloned();
    let metadata_value = fields
        .get("metadata")
        .and_then(|value| serde_json::from_str::<Value>(value).ok());

    let asset_id = uuid::Uuid::new_v4().to_string();
    let checksum = Sha1::digest(&bytes).to_vec();
    let conn = state.db.connect().await?;

    let mut existing_rows = conn
        .query(
            "SELECT id FROM asset WHERE ownerId = ?1 AND checksum = ?2 AND libraryId IS NULL",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Blob(checksum.clone()),
            ],
        )
        .await?;
    if let Some(row) = existing_rows.next().await? {
        let id = text(&row, 0)?;
        attach_shared_link(&state, &auth, &id).await?;
        return Ok((
            StatusCode::OK,
            Json(json!({ "id": id, "status": "duplicate" })),
        )
            .into_response());
    }

    let quota = auth.user.quota_size_in_bytes;
    if let Some(quota) = quota {
        if auth.user.quota_usage_in_bytes + bytes.len() as i64 > quota {
            return Err(ApiError::BadRequest("Quota has been exceeded!".to_string()));
        }
    }

    let ext = extension(&original_file_name);
    let upload_dir = state
        .config
        .media_location
        .join("upload")
        .join(&auth.user.id);
    tokio::fs::create_dir_all(&upload_dir)
        .await
        .map_err(|error| {
            ApiError::Internal(format!("Unable to create upload directory: {error}"))
        })?;
    let original_path = upload_dir.join(format!("{asset_id}{ext}"));
    let logical_original_path = crate::media_path::logical_path(&state, &original_path);
    tokio::fs::write(&original_path, &bytes)
        .await
        .map_err(|error| ApiError::Internal(format!("Unable to write file: {error}")))?;

    let now = auth::now_iso();
    let update_id = uuid::Uuid::new_v4().to_string();
    let asset_type = asset_type_for(&original_file_name);
    let metadata_paused = crate::jobs::is_paused(&state, "metadataExtraction")
        .await
        .unwrap_or(false);
    let mut meta = if metadata_paused {
        let (width, height) = image_dimensions(&original_path);
        crate::metadata::ExtractedMetadata {
            width,
            height,
            ..Default::default()
        }
    } else {
        crate::metadata::extract_metadata(&bytes, &original_path, &original_file_name)
    };
    if duration.is_none() {
        duration = meta.duration;
    }
    let (extracted_width, extracted_height) = match (meta.width, meta.height) {
        (Some(width), Some(height)) => (Some(width), Some(height)),
        _ => image_dimensions(&original_path),
    };
    let sidewards = matches!(meta.orientation.as_deref(), Some("5" | "6" | "7" | "8"));
    let (width, height) = if sidewards {
        (extracted_height, extracted_width)
    } else {
        (extracted_width, extracted_height)
    };
    if let Some(created_at) = &meta.file_created_at {
        file_created_at = created_at.clone();
    }
    let local_date_time = meta
        .local_date_time
        .clone()
        .unwrap_or_else(|| file_created_at.clone());
    let mut live_photo_video_id = live_photo_video_id;
    if let Some(rating) = sidecar_bytes
        .as_ref()
        .and_then(|bytes| extract_xmp_rating(bytes))
        .or_else(|| extract_xmp_rating(&bytes))
    {
        meta.rating = Some(rating);
    }

    let insert_result = conn
        .execute(
            "INSERT INTO asset (id, ownerId, type, originalPath, fileCreatedAt, fileModifiedAt, isFavorite, duration, checksum, checksumAlgorithm, livePhotoVideoId, updatedAt, createdAt, originalFileName, thumbhash, isOffline, libraryId, isExternal, deletedAt, localDateTime, stackId, duplicateId, status, updateId, visibility, width, height, isEdited)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'sha1', ?10, ?11, ?12, ?13, NULL, 0, NULL, 0, NULL, ?14, NULL, NULL, 'active', ?15, ?16, ?17, ?18, 0)",
            vec![
                turso::Value::Text(asset_id.clone()),
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(asset_type.to_string()),
                turso::Value::Text(logical_original_path.clone()),
                turso::Value::Text(file_created_at.clone()),
                turso::Value::Text(file_modified_at.clone()),
                turso::Value::Integer(i64::from(is_favorite)),
                duration.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
                turso::Value::Blob(checksum),
                live_photo_video_id.clone().map(turso::Value::Text).unwrap_or(turso::Value::Null),
                turso::Value::Text(now.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(original_file_name.clone()),
                turso::Value::Text(local_date_time.clone()),
                turso::Value::Text(update_id.clone()),
                turso::Value::Text(visibility.clone()),
                width.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
                height.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            ],
        )
        .await;
    if let Err(error) = insert_result {
        let _ = tokio::fs::remove_file(&original_path).await;
        return Err(ApiError::from(error));
    }

    insert_asset_exif_row(&conn, &asset_id, &meta, bytes.len() as i64, &now).await?;
    upsert_asset_keyframes(&conn, &asset_id, &meta).await?;
    crate::text_index::refresh_asset(&conn, &asset_id).await?;
    let mut added_bytes = bytes.len() as i64;
    if let Some(video) = meta.motion_video.clone() {
        let motion_id = create_motion_asset(
            &state,
            &conn,
            &auth.user.id,
            &original_file_name,
            &video,
            &file_created_at,
            &file_modified_at,
            &local_date_time,
            &upload_dir,
            &now,
        )
        .await?;
        if let Some((new_id, new_bytes)) = motion_id {
            if new_bytes {
                added_bytes += video.len() as i64;
            }
            live_photo_video_id = Some(new_id.clone());
            conn.execute(
                "UPDATE asset SET livePhotoVideoId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                vec![
                    turso::Value::Text(new_id),
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(asset_id.clone()),
                ],
            )
            .await?;
        }
    }

    if let Some(sidecar) = sidecar_bytes {
        let sidecar_path = upload_dir.join(format!("{asset_id}.xmp"));
        let logical_sidecar_path = crate::media_path::logical_path(&state, &sidecar_path);
        let _ = tokio::fs::write(&sidecar_path, sidecar).await;
        conn.execute(
            "INSERT INTO asset_file (id, assetId, createdAt, updatedAt, type, path, updateId, isEdited, isProgressive, isTransparent) VALUES (?1, ?2, ?3, ?4, 'sidecar', ?5, ?6, 0, 0, 0)",
            vec![
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(asset_id.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(logical_sidecar_path),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
    }

    if let Some(metadata) = metadata_value {
        for item in metadata.as_array().into_iter().flatten() {
            if let (Some(key), Some(value)) =
                (item.get("key").and_then(Value::as_str), item.get("value"))
            {
                upsert_asset_metadata_inner(&state, &asset_id, key, value, &now).await?;
            }
        }
    }

    conn.execute(
        "UPDATE user SET quotaUsageInBytes = quotaUsageInBytes + ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
        vec![
            turso::Value::Integer(added_bytes),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;

    attach_shared_link(&state, &auth, &asset_id).await?;
    let asset = get_asset_row(&state, &asset_id)
        .await?
        .ok_or_else(|| ApiError::Internal("Uploaded asset not found".to_string()))?;
    let body = asset_json(&state, &asset, Some(&auth)).await?;
    state.realtime.publish("on_upload_success", body);
    if let Some(motion_id) = &live_photo_video_id {
        conn.execute(
            "UPDATE asset SET visibility = 'hidden', updatedAt = ?1, updateId = ?2 WHERE id = ?3",
            vec![
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(motion_id.clone()),
            ],
        )
        .await?;
        state
            .realtime
            .publish("on_asset_hidden", Value::String(motion_id.clone()));
    }
    if metadata_paused {
        crate::jobs::enqueue(
            &state,
            "metadataExtraction",
            "AssetExtractMetadata",
            json!({ "id": asset_id }),
        )
        .await?;
    } else {
        crate::jobs::mark_metadata_extracted(&state, &asset_id).await?;
    }
    crate::jobs::enqueue(
        &state,
        "thumbnailGeneration",
        "AssetGenerateThumbnails",
        json!({ "id": asset_id }),
    )
    .await?;
    crate::ml::enqueue_asset_ml_jobs(&state, &asset_id).await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": asset_id, "status": "created" })),
    )
        .into_response())
}

pub(crate) async fn apply_metadata_to_asset(state: &AppState, asset_id: &str) -> ApiResult<bool> {
    let Some(asset) = get_asset_row(state, asset_id).await? else {
        return Ok(false);
    };
    let resolved_path = resolve_asset_path(state, &asset);
    let path = resolved_path.as_path();
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(_) => return Ok(false),
    };
    let mut meta = crate::metadata::extract_metadata(&bytes, path, &asset.original_file_name);
    let conn = state.db.connect().await?;
    let mut sidecar_rows = conn
        .query(
            "SELECT path FROM asset_file WHERE assetId = ?1 AND type = 'sidecar' LIMIT 1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    if let Some(row) = sidecar_rows.next().await? {
        let sidecar_path = text(&row, 0)?;
        if let Ok(sidecar) =
            tokio::fs::read(crate::media_path::resolve_path(state, &sidecar_path)).await
        {
            if let Some(rating) = extract_xmp_rating(&sidecar) {
                meta.rating = Some(rating);
            }
        }
    }
    drop(sidecar_rows);
    let now = auth::now_iso();
    let file_created_at = meta
        .file_created_at
        .clone()
        .unwrap_or_else(|| asset.file_created_at.clone());
    let local_date_time = meta
        .local_date_time
        .clone()
        .unwrap_or_else(|| asset.local_date_time.clone());
    let sidewards = matches!(meta.orientation.as_deref(), Some("5" | "6" | "7" | "8"));
    let (computed_width, computed_height) = if sidewards {
        (meta.height, meta.width)
    } else {
        (meta.width, meta.height)
    };
    let width = computed_width.or(asset.width);
    let height = computed_height.or(asset.height);
    let duration = meta.duration.or(asset.duration);
    conn.execute(
        "UPDATE asset SET fileCreatedAt = ?1, localDateTime = ?2, width = ?3, height = ?4, duration = ?5, updatedAt = ?6, updateId = ?7 WHERE id = ?8",
        vec![
            turso::Value::Text(file_created_at.clone()),
            turso::Value::Text(local_date_time.clone()),
            width.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            height.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            duration.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(asset_id.to_string()),
        ],
    )
    .await?;
    conn.execute(
        "DELETE FROM asset_exif WHERE assetId = ?1",
        vec![turso::Value::Text(asset_id.to_string())],
    )
    .await?;
    if meta.date_time_original.is_none() {
        meta.date_time_original = Some(asset.file_created_at.clone());
    }
    insert_asset_exif_row(&conn, asset_id, &meta, bytes.len() as i64, &now).await?;
    upsert_asset_keyframes(&conn, asset_id, &meta).await?;
    crate::text_index::refresh_asset(&conn, asset_id).await?;
    if let Some(video) = meta.motion_video.clone() {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        if let Some((motion_id, is_new)) = create_motion_asset(
            state,
            &conn,
            &asset.owner_id,
            &asset.original_file_name,
            &video,
            &file_created_at,
            &asset.file_modified_at,
            &local_date_time,
            parent,
            &now,
        )
        .await?
        {
            if is_new {
                conn.execute(
                    "UPDATE user SET quotaUsageInBytes = quotaUsageInBytes + ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                    vec![
                        turso::Value::Integer(video.len() as i64),
                        turso::Value::Text(now.clone()),
                        turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                        turso::Value::Text(asset.owner_id.clone()),
                    ],
                )
                .await?;
            }
            conn.execute(
                "UPDATE asset SET livePhotoVideoId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                vec![
                    turso::Value::Text(motion_id),
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(asset_id.to_string()),
                ],
            )
            .await?;
        }
    }
    conn.execute(
        "INSERT INTO asset_job_status (assetId, metadataExtractedAt) VALUES (?1, ?2) ON CONFLICT(assetId) DO UPDATE SET metadataExtractedAt = excluded.metadataExtractedAt",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(now),
        ],
    )
    .await?;
    Ok(true)
}

pub(crate) async fn upsert_asset_keyframes(
    conn: &turso::Connection,
    asset_id: &str,
    meta: &crate::metadata::ExtractedMetadata,
) -> ApiResult<()> {
    let Some(keyframes) = &meta.keyframes else {
        conn.execute(
            "DELETE FROM asset_keyframe WHERE assetId = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
        return Ok(());
    };
    conn.execute(
        "DELETE FROM asset_keyframe WHERE assetId = ?1",
        vec![turso::Value::Text(asset_id.to_string())],
    )
    .await?;
    conn.execute(
        "INSERT INTO asset_keyframe (assetId, pts, accDuration, ownDuration, totalDuration, packetCount, outputFrames) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(serde_json::to_string(&keyframes.pts).unwrap_or_default()),
            turso::Value::Text(serde_json::to_string(&keyframes.acc_duration).unwrap_or_default()),
            turso::Value::Text(serde_json::to_string(&keyframes.own_duration).unwrap_or_default()),
            turso::Value::Integer(keyframes.total_duration),
            turso::Value::Integer(keyframes.packet_count),
            turso::Value::Integer(keyframes.output_frames),
        ],
    )
    .await?;
    Ok(())
}

pub(crate) async fn insert_asset_exif_row(
    conn: &turso::Connection,
    asset_id: &str,
    meta: &crate::metadata::ExtractedMetadata,
    file_size: i64,
    now: &str,
) -> ApiResult<()> {
    let mut params = vec![
        turso::Value::Text(asset_id.to_string()),
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Null,
        turso::Value::Text(now.to_string()),
        turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        turso::Value::Null,
    ];
    for (index, (_, value)) in crate::metadata::exif_values(meta, file_size)
        .iter()
        .enumerate()
    {
        let target = index + 1;
        if target < 30 {
            params[target] = row_to_turso(value);
        }
    }
    conn.execute(
        "INSERT INTO asset_exif (assetId, make, model, exifImageWidth, exifImageHeight, fileSizeInByte, orientation, dateTimeOriginal, modifyDate, lensModel, fNumber, focalLength, iso, latitude, longitude, city, state, country, description, fps, exposureTime, livePhotoCID, timeZone, projectionType, profileDescription, colorspace, bitsPerSample, autoStackId, rating, tags, updatedAt, updateId, lockedProperties) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33)",
        params,
    )
    .await?;
    Ok(())
}

fn row_to_turso(value: &Value) -> turso::Value {
    match value {
        Value::Null => turso::Value::Null,
        Value::Bool(flag) => turso::Value::Integer(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                turso::Value::Integer(integer)
            } else if let Some(real) = number.as_f64() {
                turso::Value::Real(real)
            } else {
                turso::Value::Null
            }
        }
        Value::String(text) => turso::Value::Text(text.clone()),
        other => turso::Value::Text(other.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_motion_asset(
    state: &AppState,
    conn: &turso::Connection,
    owner_id: &str,
    original_file_name: &str,
    video: &[u8],
    file_created_at: &str,
    file_modified_at: &str,
    local_date_time: &str,
    upload_dir: &Path,
    now: &str,
) -> ApiResult<Option<(String, bool)>> {
    let checksum = Sha1::digest(video).to_vec();
    let mut existing = conn
        .query(
            "SELECT id FROM asset WHERE ownerId = ?1 AND checksum = ?2 AND libraryId IS NULL LIMIT 1",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Blob(checksum.clone()),
            ],
        )
        .await?;
    if let Some(row) = existing.next().await? {
        let id = text(&row, 0)?;
        conn.execute(
            "UPDATE asset SET visibility = CASE WHEN visibility = 'timeline' THEN 'hidden' ELSE visibility END, updatedAt = ?1, updateId = ?2 WHERE id = ?3",
            vec![
                turso::Value::Text(now.to_string()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(id.clone()),
            ],
        )
        .await?;
        return Ok(Some((id, false)));
    }
    let motion_id = uuid::Uuid::new_v4().to_string();
    let motion_path = upload_dir.join(format!("{motion_id}.mp4"));
    tokio::fs::write(&motion_path, video)
        .await
        .map_err(|error| ApiError::Internal(format!("Unable to write motion video: {error}")))?;
    let mut parser = MediaParser::new();
    let mut duration = None;
    let mut motion_width = None;
    let mut motion_height = None;
    let fps: Option<f64> = None;
    if let Ok(source) = MediaSource::from_memory(video.to_vec()) {
        if let Ok(track) = parser.parse_track(source) {
            duration = track
                .get(TrackInfoTag::DurationMs)
                .and_then(|value| value.try_as_integer());
            motion_width = track
                .get(TrackInfoTag::Width)
                .and_then(|value| value.try_as_integer());
            motion_height = track
                .get(TrackInfoTag::Height)
                .and_then(|value| value.try_as_integer());
        }
    }
    let stem = Path::new(original_file_name)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("motion");
    let motion_name = format!("{stem}.mp4");
    let update_id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO asset (id, ownerId, type, originalPath, fileCreatedAt, fileModifiedAt, isFavorite, duration, checksum, checksumAlgorithm, livePhotoVideoId, updatedAt, createdAt, originalFileName, thumbhash, isOffline, libraryId, isExternal, deletedAt, localDateTime, stackId, duplicateId, status, updateId, visibility, width, height, isEdited) VALUES (?1, ?2, 'VIDEO', ?3, ?4, ?5, 0, ?6, ?7, 'sha1', NULL, ?8, ?8, ?9, NULL, 0, NULL, 0, NULL, ?10, NULL, NULL, 'active', ?11, 'hidden', ?12, ?13, 0)",
        vec![
            turso::Value::Text(motion_id.clone()),
            turso::Value::Text(owner_id.to_string()),
            turso::Value::Text(crate::media_path::logical_path(state, &motion_path)),
            turso::Value::Text(file_created_at.to_string()),
            turso::Value::Text(file_modified_at.to_string()),
            duration.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            turso::Value::Blob(checksum),
            turso::Value::Text(now.to_string()),
            turso::Value::Text(motion_name),
            turso::Value::Text(local_date_time.to_string()),
            turso::Value::Text(update_id),
            motion_width.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            motion_height.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
        ],
    )
    .await?;
    crate::text_index::refresh_asset(conn, &motion_id).await?;
    conn.execute(
        "INSERT INTO asset_exif (assetId, fileSizeInByte, description, fps, updatedAt, updateId) VALUES (?1, ?2, '', ?3, ?4, ?5)",
        vec![
            turso::Value::Text(motion_id.clone()),
            turso::Value::Integer(video.len() as i64),
            fps.map(turso::Value::Real).unwrap_or(turso::Value::Null),
            turso::Value::Text(now.to_string()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    let _ = state;
    Ok(Some((motion_id, true)))
}

fn image_dimensions(path: &Path) -> (Option<i64>, Option<i64>) {
    match image::image_dimensions(path) {
        Ok((width, height)) => (Some(width as i64), Some(height as i64)),
        Err(_) => (None, None),
    }
}

pub(crate) fn extract_xmp_rating(bytes: &[u8]) -> Option<i64> {
    let content = String::from_utf8_lossy(bytes);
    let patterns = ["xmp:Rating=\"", "xmp:Rating='", "Rating=\""];
    for pattern in patterns {
        if let Some(index) = content.find(pattern) {
            let rest = &content[index + pattern.len()..];
            let end = rest.find(['"', '\'', ' ', '>']).unwrap_or(rest.len());
            if let Ok(value) = rest[..end].parse::<i64>() {
                return Some(value);
            }
        }
    }
    None
}

pub(crate) async fn upsert_asset_metadata_inner(
    state: &AppState,
    asset_id: &str,
    key: &str,
    value: &Value,
    now: &str,
) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO asset_metadata (assetId, key, value, updateId, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(assetId, key) DO UPDATE SET value = excluded.value, updateId = excluded.updateId, updatedAt = excluded.updatedAt",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(key.to_string()),
            turso::Value::Text(value.to_string()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(now.to_string()),
        ],
    )
    .await?;
    Ok(())
}

pub(crate) async fn attach_shared_link(
    state: &AppState,
    auth: &CurrentAuth,
    asset_id: &str,
) -> ApiResult<()> {
    let Some(link) = &auth.shared_link else {
        return Ok(());
    };
    let conn = state.db.connect().await?;
    if let Some(album_id) = &link.album_id {
        conn.execute(
            "INSERT OR IGNORE INTO album_asset (albumId, assetId, createdAt, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?5)",
            vec![
                turso::Value::Text(album_id.clone()),
                turso::Value::Text(asset_id.to_string()),
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
    } else {
        conn.execute(
            "INSERT OR IGNORE INTO shared_link_asset (assetId, sharedLinkId) VALUES (?1, ?2)",
            vec![
                turso::Value::Text(asset_id.to_string()),
                turso::Value::Text(link.id.clone()),
            ],
        )
        .await?;
    }
    Ok(())
}

pub async fn get_asset(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let asset = require_asset_read(&state, &auth, &id).await?;
    Ok(Json(asset_json(&state, &asset, Some(&auth)).await?))
}

pub async fn statistics(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(query): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.statistics")?;
    let query = query.unwrap_or_default();
    asset_statistics_for(&state, &auth.user.id, &query).await
}

pub(crate) async fn asset_statistics_for(
    state: &AppState,
    owner_id: &str,
    query: &str,
) -> ApiResult<Json<Value>> {
    let is_trashed = auth::query_param(query, "isTrashed")
        .map(|value| value == "true" || value == "1")
        .unwrap_or(false);
    let mut clauses = vec!["ownerId = ?1".to_string()];
    let mut params = vec![turso::Value::Text(owner_id.to_string())];
    match auth::query_param(query, "visibility") {
        Some(visibility) => {
            params.push(turso::Value::Text(visibility));
            clauses.push(format!("visibility = ?{}", params.len()));
        }
        None => clauses.push("visibility IN ('archive', 'timeline')".to_string()),
    }
    if let Some(is_favorite) = auth::query_param(query, "isFavorite") {
        params.push(turso::Value::Integer(i64::from(
            is_favorite == "true" || is_favorite == "1",
        )));
        clauses.push(format!("isFavorite = ?{}", params.len()));
    }
    if is_trashed {
        clauses.push("deletedAt IS NOT NULL".to_string());
        clauses.push("status != 'deleted'".to_string());
    } else {
        clauses.push("deletedAt IS NULL".to_string());
    }
    let conn = state.db.connect().await?;
    let sql = format!(
        "SELECT COALESCE(SUM(CASE WHEN type = 'IMAGE' THEN 1 ELSE 0 END), 0), COALESCE(SUM(CASE WHEN type = 'VIDEO' THEN 1 ELSE 0 END), 0), COUNT(*) FROM asset WHERE {}",
        clauses.join(" AND ")
    );
    let mut rows = conn.query(sql, params).await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::Internal("Statistics query failed".to_string()))?;
    Ok(Json(json!({
        "images": integer(&row, 0)?,
        "videos": integer(&row, 1)?,
        "total": integer(&row, 2)?,
    })))
}

fn validate_asset_update(body: &Value) -> ApiResult<()> {
    let mut issues = Vec::new();
    if let Some(value) = body.get("rating") {
        if !value.is_null() {
            match value.as_i64() {
                Some(rating) if (-1..=5).contains(&rating) && rating != 0 => {}
                Some(_) => issues.push(json!({
                    "path": "rating",
                    "message": "Rating must be -1 or between 1 and 5",
                })),
                None => issues.push(json!({
                    "path": "rating",
                    "message": "Invalid input",
                })),
            }
        }
    }
    if let Some(value) = body.get("latitude") {
        if !value.is_null() {
            match value.as_f64() {
                Some(latitude) if (-90.0..=90.0).contains(&latitude) => {}
                _ => issues.push(json!({
                    "path": "latitude",
                    "message": "Latitude must be between -90 and 90",
                })),
            }
        }
    }
    if let Some(value) = body.get("longitude") {
        if !value.is_null() {
            match value.as_f64() {
                Some(longitude) if (-180.0..=180.0).contains(&longitude) => {}
                _ => issues.push(json!({
                    "path": "longitude",
                    "message": "Longitude must be between -180 and 180",
                })),
            }
        }
    }
    if !issues.is_empty() {
        return Err(ApiError::Validation(issues));
    }
    Ok(())
}

pub async fn update_asset(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.update")?;
    validate_asset_update(&body)?;
    let asset = require_asset_owner(&state, &auth, &id, "asset.update", "asset.update").await?;
    apply_asset_update(&state, &asset, &body).await?;
    let asset = get_asset_row(&state, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound("Asset not found".to_string()))?;
    let json = asset_json(&state, &asset, Some(&auth)).await?;
    state.realtime.publish("on_asset_update", json.clone());
    Ok(Json(json))
}

async fn apply_asset_update(state: &AppState, asset: &AssetRow, body: &Value) -> ApiResult<()> {
    let now = auth::now_iso();
    let conn = state.db.connect().await?;
    let mut sets = vec!["updatedAt = ?1".to_string()];
    let mut params = vec![turso::Value::Text(now.clone())];
    let mut next = 2;
    if let Some(value) = body.get("isFavorite").and_then(Value::as_bool) {
        sets.push(format!("isFavorite = ?{next}"));
        params.push(turso::Value::Integer(i64::from(value)));
        next += 1;
    }
    if let Some(value) = body.get("visibility").and_then(Value::as_str) {
        sets.push(format!("visibility = ?{next}"));
        params.push(turso::Value::Text(value.to_string()));
        next += 1;
    }
    if let Some(value) = body.get("duplicateId") {
        sets.push(format!("duplicateId = ?{next}"));
        params.push(
            value
                .as_str()
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
        );
        next += 1;
    }
    if let Some(value) = body.get("livePhotoVideoId") {
        if let Some(target_id) = value.as_str() {
            let target = get_asset_row(state, target_id).await?.ok_or_else(|| {
                ApiError::BadRequest("Not found or no asset.update access".to_string())
            })?;
            if target.owner_id != asset.owner_id {
                return Err(ApiError::BadRequest(
                    "Not found or no asset.update access".to_string(),
                ));
            }
            if target.asset_type != "VIDEO" {
                return Err(ApiError::BadRequest(
                    "Live photo video must be a video".to_string(),
                ));
            }
            sets.push(format!("livePhotoVideoId = ?{next}"));
            params.push(turso::Value::Text(target_id.to_string()));
            next += 1;
        } else {
            sets.push(format!("livePhotoVideoId = ?{next}"));
            params.push(turso::Value::Null);
            next += 1;
        }
    }
    if next > 2 {
        sets.push(format!("updateId = ?{next}"));
        params.push(turso::Value::Text(uuid::Uuid::new_v4().to_string()));
        next += 1;
        params.push(turso::Value::Text(asset.id.clone()));
        let sql = format!("UPDATE asset SET {} WHERE id = ?{next}", sets.join(", "));
        conn.execute(sql, params).await?;
    }

    let mut exif_sets: Vec<String> = Vec::new();
    let mut exif_params: Vec<turso::Value> = Vec::new();
    let mut exif_next = 1;
    let mut locked_changes: Vec<&str> = Vec::new();
    let explicit_time_zone = body.get("timeZone").and_then(Value::as_str);
    if let Some(value) = body.get("description") {
        exif_sets.push(format!("description = ?{exif_next}"));
        exif_params.push(turso::Value::Text(value.as_str().unwrap_or("").to_string()));
        exif_next += 1;
        locked_changes.push("description");
    }
    if let Some(value) = body.get("rating") {
        exif_sets.push(format!("rating = ?{exif_next}"));
        exif_params.push(
            value
                .as_i64()
                .map(turso::Value::Integer)
                .unwrap_or(turso::Value::Null),
        );
        exif_next += 1;
        locked_changes.push("rating");
    }
    if let Some(value) = body.get("latitude").and_then(Value::as_f64) {
        exif_sets.push(format!("latitude = ?{exif_next}"));
        exif_params.push(turso::Value::Real(value));
        exif_next += 1;
        locked_changes.push("latitude");
    }
    if let Some(value) = body.get("longitude").and_then(Value::as_f64) {
        exif_sets.push(format!("longitude = ?{exif_next}"));
        exif_params.push(turso::Value::Real(value));
        exif_next += 1;
        locked_changes.push("longitude");
    }
    let mut date_time_updated = false;
    if let Some(value) = body.get("dateTimeOriginal").and_then(Value::as_str) {
        let (normalized, derived_time_zone) = normalize_datetime(value);
        exif_sets.push(format!("dateTimeOriginal = ?{exif_next}"));
        exif_params.push(turso::Value::Text(normalized));
        exif_next += 1;
        exif_sets.push(format!("timeZone = ?{exif_next}"));
        exif_params.push(turso::Value::Text(
            explicit_time_zone
                .map(ToString::to_string)
                .unwrap_or(derived_time_zone),
        ));
        exif_next += 1;
        locked_changes.push("dateTimeOriginal");
        locked_changes.push("timeZone");
        date_time_updated = true;
    }
    if let Some(relative) = body.get("dateTimeRelative").and_then(Value::as_i64) {
        let (current, existing_time_zone) = fetch_date_time_info(state, &asset.id).await?;
        let current = current.unwrap_or_else(|| asset.file_created_at.clone());
        let parsed = DateTime::parse_from_rfc3339(&current)
            .map(|value| value.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let shifted = parsed + chrono::Duration::minutes(relative);
        exif_sets.push(format!("dateTimeOriginal = ?{exif_next}"));
        exif_params.push(turso::Value::Text(
            shifted.format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
        ));
        exif_next += 1;
        if let Some(time_zone) = explicit_time_zone
            .map(ToString::to_string)
            .or(existing_time_zone)
        {
            exif_sets.push(format!("timeZone = ?{exif_next}"));
            exif_params.push(turso::Value::Text(time_zone));
            exif_next += 1;
            locked_changes.push("timeZone");
        }
        locked_changes.push("dateTimeOriginal");
        date_time_updated = true;
    }
    if !date_time_updated {
        if let Some(time_zone) = explicit_time_zone {
            exif_sets.push(format!("timeZone = ?{exif_next}"));
            exif_params.push(turso::Value::Text(time_zone.to_string()));
            exif_next += 1;
            locked_changes.push("timeZone");
        }
    }
    if !exif_sets.is_empty() {
        conn.execute(
            "INSERT OR IGNORE INTO asset_exif (assetId, description, updatedAt, updateId) VALUES (?1, '', ?2, ?3)",
            vec![
                turso::Value::Text(asset.id.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
        let mut rows = conn
            .query(
                "SELECT lockedProperties FROM asset_exif WHERE assetId = ?1",
                vec![turso::Value::Text(asset.id.clone())],
            )
            .await?;
        let existing_locked = match rows.next().await? {
            Some(row) => opt_text(&row, 0)?
                .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
                .unwrap_or_default(),
            None => Vec::new(),
        };
        drop(rows);
        let mut locked = existing_locked;
        for change in locked_changes {
            if !locked.iter().any(|item| item == change) {
                locked.push(change.to_string());
            }
        }
        exif_sets.push(format!("lockedProperties = ?{exif_next}"));
        exif_params.push(turso::Value::Text(json!(locked).to_string()));
        exif_next += 1;
        exif_sets.push(format!("updatedAt = ?{exif_next}"));
        exif_params.push(turso::Value::Text(now.clone()));
        exif_next += 1;
        exif_sets.push(format!("updateId = ?{exif_next}"));
        exif_params.push(turso::Value::Text(uuid::Uuid::new_v4().to_string()));
        exif_next += 1;
        exif_params.push(turso::Value::Text(asset.id.clone()));
        let sql = format!(
            "UPDATE asset_exif SET {} WHERE assetId = ?{exif_next}",
            exif_sets.join(", ")
        );
        conn.execute(sql, exif_params).await?;
    }
    if body.get("description").is_some() {
        crate::text_index::refresh_asset(&conn, &asset.id).await?;
    }
    if body.get("latitude").is_some() || body.get("longitude").is_some() {
        let mut rows = conn
            .query(
                "SELECT latitude, longitude FROM asset_exif WHERE assetId = ?1",
                vec![turso::Value::Text(asset.id.clone())],
            )
            .await?;
        let coords = match rows.next().await? {
            Some(row) => (opt_real(&row, 0)?, opt_real(&row, 1)?),
            None => (None, None),
        };
        drop(rows);
        if let (Some(latitude), Some(longitude)) = coords {
            let geo = crate::geodata::reverse_geocode(latitude, longitude);
            let city = geo.as_ref().and_then(|value| value.city.clone());
            let state = geo.as_ref().and_then(|value| value.state.clone());
            let country = geo.as_ref().and_then(|value| value.country.clone());
            conn.execute(
                "UPDATE asset_exif SET city = ?1, state = ?2, country = ?3 WHERE assetId = ?4",
                vec![
                    city.map(turso::Value::Text).unwrap_or(turso::Value::Null),
                    state.map(turso::Value::Text).unwrap_or(turso::Value::Null),
                    country
                        .map(turso::Value::Text)
                        .unwrap_or(turso::Value::Null),
                    turso::Value::Text(asset.id.clone()),
                ],
            )
            .await?;
        }
    }
    Ok(())
}

async fn fetch_date_time_info(
    state: &AppState,
    asset_id: &str,
) -> ApiResult<(Option<String>, Option<String>)> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT dateTimeOriginal, timeZone FROM asset_exif WHERE assetId = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok((opt_text(&row, 0)?, opt_text(&row, 1)?)),
        None => Ok((None, None)),
    }
}

fn normalize_datetime(value: &str) -> (String, String) {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        let offset = parsed.offset().local_minus_utc() / 3600;
        let time_zone = if offset == 0 {
            "UTC".to_string()
        } else {
            format!("UTC{offset:+}")
        };
        return (
            parsed
                .with_timezone(&Utc)
                .format("%Y-%m-%dT%H:%M:%S+00:00")
                .to_string(),
            time_zone,
        );
    }
    let parsed = DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S %z")
        .or_else(|_| DateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%z"));
    if let Ok(parsed) = parsed {
        let offset = parsed.offset().local_minus_utc() / 3600;
        let time_zone = if offset == 0 {
            "UTC".to_string()
        } else {
            format!("UTC{offset:+}")
        };
        return (
            parsed
                .with_timezone(&Utc)
                .format("%Y-%m-%dT%H:%M:%S+00:00")
                .to_string(),
            time_zone,
        );
    }
    (
        DateTime::<Utc>::from_naive_utc_and_offset(
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f")
                .unwrap_or_else(|_| Utc::now().naive_utc()),
            Utc,
        )
        .format("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string(),
        "UTC".to_string(),
    )
}

pub async fn update_assets_bulk(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("asset.update")?;
    validate_asset_update(&body)?;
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
        .ok_or_else(|| {
            ApiError::Validation(vec![json!({
                "path": "ids",
                "message": "Invalid input",
            })])
        })?;
    for id in ids {
        let asset = get_asset_row(&state, &id).await?;
        let Some(asset) = asset else { continue };
        if asset.owner_id != auth.user.id {
            continue;
        }
        apply_asset_update(&state, &asset, &body).await?;
        if let Ok(Some(updated)) = get_asset_row(&state, &id).await {
            if let Ok(json) = asset_json(&state, &updated, Some(&auth)).await {
                state.realtime.publish("on_asset_update", json);
            }
        }
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn delete_assets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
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
    let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
    let conn = state.db.connect().await?;
    for id in ids {
        let Some(asset) = get_asset_row(&state, &id).await? else {
            return Err(ApiError::BadRequest(
                "Not found or no asset.delete access".to_string(),
            ));
        };
        if asset.owner_id != auth.user.id {
            return Err(ApiError::BadRequest(
                "Not found or no asset.delete access".to_string(),
            ));
        }
        if force {
            conn.execute(
                "DELETE FROM asset WHERE id = ?1",
                vec![turso::Value::Text(id.clone())],
            )
            .await?;
            let _ = tokio::fs::remove_file(resolve_asset_path(&state, &asset)).await;
            state
                .realtime
                .publish("on_asset_delete", Value::String(id.clone()));
            if let Some(motion_id) = &asset.live_photo_video_id {
                let mut refs = conn
                    .query(
                        "SELECT COUNT(*) FROM asset WHERE livePhotoVideoId = ?1 AND deletedAt IS NULL",
                        vec![turso::Value::Text(motion_id.clone())],
                    )
                    .await?;
                let remaining = match refs.next().await? {
                    Some(row) => integer(&row, 0)?,
                    None => 0,
                };
                drop(refs);
                if remaining == 0 {
                    if let Some(motion) = get_asset_row(&state, motion_id).await? {
                        conn.execute(
                            "DELETE FROM asset WHERE id = ?1",
                            vec![turso::Value::Text(motion_id.clone())],
                        )
                        .await?;
                        let _ = tokio::fs::remove_file(resolve_asset_path(&state, &motion)).await;
                        state
                            .realtime
                            .publish("on_asset_delete", Value::String(motion_id.clone()));
                    }
                }
            }
        } else {
            let now = auth::now_iso();
            conn.execute(
                "UPDATE asset SET deletedAt = ?1, status = 'trashed', updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                vec![
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(now),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(id.clone()),
                ],
            )
            .await?;
            if let Ok(Some(updated)) = get_asset_row(&state, &id).await
                && let Ok(json) = asset_json(&state, &updated, Some(&auth)).await
            {
                state.realtime.publish("on_asset_update", json);
            }
        }
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn original(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    auth.require_permission("asset.download")?;
    let asset = require_asset_read(&state, &auth, &id).await?;
    let mime = mime_for(&asset.original_file_name);
    serve_file(&resolve_asset_path(&state, &asset), mime, &headers).await
}

pub async fn playback(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    auth.require_permission("asset.view")?;
    let asset = require_asset_read(&state, &auth, &id).await?;
    let mime = mime_for(&asset.original_file_name);
    serve_file(&resolve_asset_path(&state, &asset), mime, &headers).await
}

async fn serve_file(
    path: &std::path::Path,
    mime: &str,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|_| ApiError::NotFound("Asset media not found".to_string()))?;
    let len = bytes.len();
    if let Some(range) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
    {
        if let Some(spec) = range.strip_prefix("bytes=") {
            let parts: Vec<&str> = spec.split('-').collect();
            if parts.len() == 2 {
                let start = parts[0].parse::<usize>().ok();
                let end = parts[1].parse::<usize>().ok();
                let (start, end) = match (start, end) {
                    (Some(start), Some(end)) => (start, end.min(len.saturating_sub(1))),
                    (Some(start), None) => (start, len.saturating_sub(1)),
                    (None, Some(suffix)) => (len.saturating_sub(suffix), len.saturating_sub(1)),
                    _ => (0, len.saturating_sub(1)),
                };
                if start <= end && end < len {
                    let slice = bytes[start..=end].to_vec();
                    let mut response = Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_TYPE, mime)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"))
                        .body(Body::from(slice))
                        .map_err(|error| ApiError::Internal(error.to_string()))?;
                    let _ = response.headers_mut();
                    return Ok(response);
                }
            }
        }
    }
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, len.to_string())
        .body(Body::from(bytes))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let _ = response.headers_mut();
    Ok(response)
}

pub async fn thumbnail(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Response> {
    auth.require_permission("asset.view")?;
    let asset = require_asset_read(&state, &auth, &id).await?;
    let query = raw.unwrap_or_default();
    let format = auth::query_param(&query, "format")
        .unwrap_or_else(|| "JPEG".to_string())
        .to_ascii_uppercase();
    let size = auth::query_param(&query, "size").unwrap_or_else(|| "thumbnail".to_string());
    let max_dim: u32 = match size.as_str() {
        "preview" => 1440,
        "fullsize" => 2048,
        _ => 360,
    };
    let path = resolve_asset_path(&state, &asset);
    let result = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, &'static str), String> {
        let img = match std::fs::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                immich_ml::image_ops::decode_image_srgb(&bytes)
                    .map_err(|error| format!("{error:#}"))
            }) {
            Ok(img) => img,
            Err(_) => {
                let output = std::process::Command::new("ffmpeg")
                    .args(["-v", "error", "-i"])
                    .arg(&path)
                    .args([
                        "-frames:v",
                        "1",
                        "-vf",
                        &format!("scale='min({max_dim},iw)':'min({max_dim},ih)':force_original_aspect_ratio=decrease"),
                        "-f",
                        "image2pipe",
                        "-vcodec",
                        "png",
                        "-",
                    ])
                    .output()
                    .map_err(|error| error.to_string())?;
                if !output.status.success() || output.stdout.is_empty() {
                    return Err("Unable to decode image or video".to_string());
                }
                immich_ml::image_ops::decode_image_srgb(&output.stdout)
                    .map_err(|error| format!("{error:#}"))?
            }
        };
        let resized = if img.width().max(img.height()) > max_dim {
            img.thumbnail(max_dim, max_dim)
        } else {
            img
        };
        let mut cursor = std::io::Cursor::new(Vec::new());
        let content_type = if format == "WEBP" {
            resized
                .write_to(&mut cursor, image::ImageFormat::WebP)
                .map_err(|error| error.to_string())?;
            "image/webp"
        } else if format == "PNG" {
            resized
                .write_to(&mut cursor, image::ImageFormat::Png)
                .map_err(|error| error.to_string())?;
            "image/png"
        } else {
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cursor, 80);
            encoder
                .encode_image(&resized)
                .map_err(|error| error.to_string())?;
            "image/jpeg"
        };
        Ok((cursor.into_inner(), content_type))
    })
    .await
    .map_err(|error| ApiError::Internal(error.to_string()))?;
    match result {
        Ok((bytes, content_type)) => {
            let response = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type)
                .header(
                    header::CACHE_CONTROL,
                    "private, max-age=31536000, immutable",
                )
                .body(Body::from(bytes))
                .map_err(|error| ApiError::Internal(error.to_string()))?;
            Ok(response)
        }
        Err(_) => {
            let mime = mime_for(&asset.original_file_name);
            serve_file(&resolve_asset_path(&state, &asset), mime, &HeaderMap::new()).await
        }
    }
}

pub async fn get_metadata(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let _ = require_asset_read(&state, &auth, &id).await?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT key, value, updatedAt FROM asset_metadata WHERE assetId = ?1 ORDER BY key",
            vec![turso::Value::Text(id)],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(json!({
            "key": text(&row, 0)?,
            "value": serde_json::from_str::<Value>(&text(&row, 1)?).unwrap_or(Value::Null),
            "updatedAt": text(&row, 2)?,
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_metadata_by_key(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath((id, key)): AxumPath<(String, String)>,
) -> ApiResult<Json<Value>> {
    let _ = require_asset_read(&state, &auth, &id).await?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT key, value, updatedAt FROM asset_metadata WHERE assetId = ?1 AND key = ?2",
            vec![turso::Value::Text(id), turso::Value::Text(key)],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        Ok(Json(json!({
            "key": text(&row, 0)?,
            "value": serde_json::from_str::<Value>(&text(&row, 1)?).unwrap_or(Value::Null),
            "updatedAt": text(&row, 2)?,
        })))
    } else {
        Err(ApiError::NotFound("Asset metadata not found".to_string()))
    }
}

pub async fn upsert_metadata(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    let _ = require_asset_owner(&state, &auth, &id, "asset.update", "asset.update").await?;
    let now = auth::now_iso();
    for item in body
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let (Some(key), Some(value)) =
            (item.get("key").and_then(Value::as_str), item.get("value"))
        {
            upsert_asset_metadata_inner(&state, &id, key, value, &now).await?;
        }
    }
    get_metadata(State(state), auth, AxumPath(id)).await
}

pub async fn delete_metadata_by_key(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath((id, key)): AxumPath<(String, String)>,
) -> ApiResult<EmptyResponse> {
    let _ = require_asset_owner(&state, &auth, &id, "asset.update", "asset.update").await?;
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM asset_metadata WHERE assetId = ?1 AND key = ?2",
        vec![turso::Value::Text(id), turso::Value::Text(key)],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn empty_array(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    let _ = auth;
    Ok(Json(json!([])))
}

pub async fn ocr_empty(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    Ok(Json(json!([])))
}

pub async fn asset_edits_put(auth: CurrentAuth) -> ApiResult<EmptyResponse> {
    auth.require_permission("asset.edit.create")?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn asset_edits_delete(auth: CurrentAuth) -> ApiResult<EmptyResponse> {
    auth.require_permission("asset.edit.delete")?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn run_asset_jobs(auth: CurrentAuth) -> ApiResult<EmptyResponse> {
    auth.require_permission("job.create")?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn bulk_upload_check(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.upload")?;
    let assets = body
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ApiError::Validation(vec![json!({
                "path": "assets",
                "message": "Invalid input",
            })])
        })?;
    let conn = state.db.connect().await?;
    let mut results = Vec::with_capacity(assets.len());
    for asset in assets {
        let id = asset.get("id").and_then(Value::as_str).ok_or_else(|| {
            ApiError::Validation(vec![json!({
                "path": "assets",
                "message": "Invalid input",
            })])
        })?;
        let checksum = asset
            .get("checksum")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ApiError::Validation(vec![json!({
                    "path": "assets",
                    "message": "Invalid input",
                })])
            })?;
        let bytes = if checksum.len() == 28 {
            BASE64
                .decode(checksum)
                .map_err(|_| ApiError::BadRequest("Invalid checksum".to_string()))?
        } else {
            hex::decode(checksum)
                .map_err(|_| ApiError::BadRequest("Invalid checksum".to_string()))?
        };
        let mut rows = conn
            .query(
                "SELECT id, deletedAt FROM asset WHERE ownerId = ?1 AND checksum = ?2 LIMIT 1",
                vec![
                    turso::Value::Text(auth.user.id.clone()),
                    turso::Value::Blob(bytes),
                ],
            )
            .await?;
        if let Some(row) = rows.next().await? {
            let asset_id = text(&row, 0)?;
            let is_trashed = opt_text(&row, 1)?.is_some();
            results.push(json!({
                "id": id,
                "action": "reject",
                "reason": "duplicate",
                "assetId": asset_id,
                "isTrashed": is_trashed,
            }));
        } else {
            results.push(json!({
                "id": id,
                "action": "accept",
            }));
        }
    }
    Ok(Json(json!({ "results": results })))
}

pub async fn get_asset_edits(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let _ = require_asset_read(&state, &auth, &id).await?;
    Ok(Json(json!({ "assetId": id, "edits": [] })))
}

pub async fn stub_no_content(auth: CurrentAuth) -> EmptyResponse {
    let _ = auth;
    EmptyResponse(StatusCode::NO_CONTENT)
}

pub async fn unused_query(_query: Query<std::collections::HashMap<String, String>>) {}
