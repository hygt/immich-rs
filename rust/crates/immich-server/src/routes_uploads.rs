use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;

use crate::auth::{self, CurrentAuth};
use crate::db::{opt_integer, opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

struct ActiveGuard {
    key: String,
    notify: Arc<Notify>,
}

static ACTIVE: LazyLock<std::sync::Mutex<HashMap<String, Arc<Notify>>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
static LOCKS: LazyLock<tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap_or_else(|error| error.into_inner());
        if active
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.notify))
        {
            active.remove(&self.key);
        }
    }
}

fn request_key(auth: &CurrentAuth, id: &str) -> String {
    format!("{}/{id}", auth.user.id)
}

fn abort_active(key: &str) {
    let notify = {
        let mut active = ACTIVE.lock().unwrap_or_else(|error| error.into_inner());
        active.remove(key)
    };
    if let Some(notify) = notify {
        notify.notify_one();
    }
}

fn register_active(key: &str) -> ActiveGuard {
    let notify = Arc::new(Notify::new());
    let previous = {
        let mut active = ACTIVE.lock().unwrap_or_else(|error| error.into_inner());
        active.insert(key.to_string(), Arc::clone(&notify))
    };
    if let Some(previous) = previous {
        previous.notify_one();
    }
    ActiveGuard {
        key: key.to_string(),
        notify,
    }
}

async fn upload_lock(id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = LOCKS.lock().await;
    Arc::clone(
        locks
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

#[derive(Clone, Default)]
struct UploadLimits {
    max_size: Option<i64>,
    min_size: Option<i64>,
    max_append_size: Option<i64>,
    min_append_size: Option<i64>,
    max_age: Option<i64>,
}

impl UploadLimits {
    fn from_config(config: &Value) -> Self {
        let get = |key: &str| {
            config
                .pointer(&format!("/upload/{key}"))
                .and_then(Value::as_i64)
        };
        Self {
            max_size: get("maxSize"),
            min_size: get("minSize").or(Some(1)),
            max_append_size: get("maxAppendSize"),
            min_append_size: get("minAppendSize"),
            max_age: get("maxAge").or(Some(259_200)),
        }
    }

    fn header(&self, age_seconds: i64) -> String {
        let mut parts = Vec::new();
        if let Some(value) = self.max_size {
            parts.push(format!("max-size={value}"));
        }
        if let Some(value) = self.min_size {
            parts.push(format!("min-size={value}"));
        }
        if let Some(value) = self.max_append_size {
            parts.push(format!("max-append-size={value}"));
        }
        if let Some(value) = self.min_append_size {
            parts.push(format!("min-append-size={value}"));
        }
        if let Some(value) = self.max_age {
            parts.push(format!("max-age={}", (value - age_seconds).max(0)));
        }
        parts.join(", ")
    }
}

fn upload_age(created_at: &str) -> i64 {
    let created = auth::parse_iso(created_at);
    (chrono::Utc::now() - created).num_seconds().max(0)
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn header_int(headers: &HeaderMap, name: &str) -> Option<i64> {
    header_value(headers, name)?.trim().parse::<i64>().ok()
}

fn structured_bool(value: &str) -> Option<bool> {
    let token = value.split(';').next()?.trim();
    match token {
        "?1" => Some(true),
        "?0" => Some(false),
        _ => None,
    }
}

fn set_header(response: &mut Response, name: &'static str, value: impl ToString) {
    if let (Ok(name), Ok(value)) = (
        HeaderName::from_bytes(name.as_bytes()),
        HeaderValue::from_str(&value.to_string()),
    ) {
        response.headers_mut().insert(name, value);
    }
}

fn set_common_headers(response: &mut Response, complete: Option<bool>, limit: Option<&str>) {
    if let Some(complete) = complete {
        set_header(
            response,
            "upload-complete",
            if complete { "?1" } else { "?0" },
        );
    }
    if let Some(limit) = limit {
        set_header(response, "upload-limit", limit);
    }
}

fn json_response(
    status: StatusCode,
    body: Value,
    complete: Option<bool>,
    limit: Option<&str>,
) -> Response {
    let mut response = (status, Json(body)).into_response();
    set_common_headers(&mut response, complete, limit);
    response
}

fn problem_response(
    status: StatusCode,
    body: Value,
    complete: Option<bool>,
    limit: Option<&str>,
    extra: &[(&'static str, String)],
) -> Response {
    let mut response = (status, Json(body)).into_response();
    if let Ok(value) = HeaderValue::from_str("application/problem+json; charset=utf-8") {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    set_common_headers(&mut response, complete, limit);
    for (name, value) in extra {
        set_header(&mut response, name, value);
    }
    response
}

fn inconsistent_length(complete: Option<bool>, limit: Option<&str>) -> Response {
    problem_response(
        StatusCode::BAD_REQUEST,
        json!({
            "type": "https://iana.org/assignments/http-problem-types#inconsistent-upload-length",
            "title": "inconsistent length values for upload",
        }),
        complete,
        limit,
        &[],
    )
}

fn offset_mismatch(expected: i64, provided: i64) -> Response {
    problem_response(
        StatusCode::CONFLICT,
        json!({
            "type": "https://iana.org/assignments/http-problem-types#mismatching-upload-offset",
            "title": "offset from request does not match offset of resource",
            "expected-offset": expected,
            "provided-offset": provided,
        }),
        None,
        None,
        &[("upload-offset", expected.to_string())],
    )
}

fn parse_structured_items(raw: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for character in raw.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' && quoted {
            escaped = true;
            continue;
        }
        if character == '"' {
            quoted = !quoted;
            current.push(character);
            continue;
        }
        if character == ',' && !quoted {
            let trimmed = current.trim().to_string();
            if !trimmed.is_empty() {
                items.push(trimmed);
            }
            current.clear();
        } else {
            current.push(character);
        }
    }
    let trimmed = current.trim().to_string();
    if !trimmed.is_empty() {
        items.push(trimmed);
    }
    items
}

fn unquote_structured(value: &str) -> String {
    let value = value.trim();
    if value.starts_with('"') && value.ends_with('"') && value.len() >= 2 {
        let inner = &value[1..value.len() - 1];
        let mut out = String::new();
        let mut escaped = false;
        for character in inner.chars() {
            if escaped {
                out.push(character);
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else {
                out.push(character);
            }
        }
        out
    } else {
        value.to_string()
    }
}

fn parse_dictionary(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for item in parse_structured_items(raw) {
        if let Some((key, value)) = item.split_once('=') {
            map.insert(key.trim().to_string(), unquote_structured(value));
        } else {
            map.insert(item.trim().to_string(), "?1".to_string());
        }
    }
    map
}

struct AssetData {
    original_file_name: String,
    file_created_at: String,
    file_modified_at: String,
    is_favorite: bool,
    visibility: String,
    live_photo_video_id: Option<String>,
    icloud_id: Option<String>,
}

fn parse_asset_data(headers: &HeaderMap) -> Result<AssetData, ApiError> {
    let raw = header_value(headers, "x-immich-asset-data")
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let map = parse_dictionary(raw);
    let original_file_name = map
        .get("original-file-name")
        .cloned()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let file_created_at = map
        .get("file-created-at")
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let file_modified_at = map
        .get("file-modified-at")
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let is_favorite = map
        .get("is-favorite")
        .map(|value| structured_bool(value).unwrap_or(value == "true"))
        .unwrap_or(false);
    let visibility = map
        .get("visibility")
        .cloned()
        .unwrap_or_else(|| "timeline".to_string());
    let live_photo_video_id = map
        .get("live-photo-video-id")
        .cloned()
        .filter(|value| !value.is_empty());
    let icloud_id = map
        .get("i-cloud-id")
        .cloned()
        .filter(|value| !value.is_empty());
    Ok(AssetData {
        original_file_name,
        file_created_at,
        file_modified_at,
        is_favorite,
        visibility,
        live_photo_video_id,
        icloud_id,
    })
}

fn parse_repr_digest(headers: &HeaderMap) -> Result<Vec<u8>, ApiError> {
    let raw = header_value(headers, "repr-digest")
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let map = parse_dictionary(raw);
    let sha = map
        .get("sha")
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let encoded = sha
        .strip_prefix(':')
        .and_then(|value| value.strip_suffix(':'))
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let bytes = BASE64
        .decode(encoded)
        .map_err(|_| ApiError::BadRequest("Validation failed".to_string()))?;
    if bytes.len() != 20 {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    Ok(bytes)
}

#[derive(Clone)]
struct PendingUpload {
    id: String,
    owner_id: String,
    shared_link_id: Option<String>,
    original_file_name: String,
    file_created_at: String,
    file_modified_at: String,
    is_favorite: bool,
    visibility: String,
    live_photo_video_id: Option<String>,
    icloud_id: Option<String>,
    checksum: Vec<u8>,
    path: String,
    size: i64,
    sidecar_path: Option<String>,
    created_at: String,
}

#[derive(Clone)]
struct CompletedUpload {
    id: String,
    path: String,
    created_at: String,
}

enum UploadLookup {
    Pending(PendingUpload),
    Completed(CompletedUpload),
}

fn pending_from_row(row: &turso::Row) -> ApiResult<PendingUpload> {
    let checksum = match row.get_value(10)? {
        turso::Value::Blob(value) => value,
        _ => Vec::new(),
    };
    Ok(PendingUpload {
        id: text(row, 0)?,
        owner_id: text(row, 1)?,
        shared_link_id: opt_text(row, 2)?,
        original_file_name: text(row, 3)?,
        file_created_at: text(row, 4)?,
        file_modified_at: text(row, 5)?,
        is_favorite: crate::db::bool_int(row, 6)?,
        visibility: text(row, 7)?,
        live_photo_video_id: opt_text(row, 8)?,
        icloud_id: opt_text(row, 9)?,
        checksum,
        path: text(row, 11)?,
        size: opt_integer(row, 12)?.unwrap_or(0),
        sidecar_path: opt_text(row, 13)?,
        created_at: text(row, 14)?,
    })
}

const PENDING_COLUMNS: &str = "id, ownerId, sharedLinkId, originalFileName, fileCreatedAt, fileModifiedAt, isFavorite, visibility, livePhotoVideoId, iCloudId, checksum, path, size, sidecarPath, createdAt";

async fn lookup_upload(
    state: &AppState,
    auth: &CurrentAuth,
    id: &str,
) -> ApiResult<Option<UploadLookup>> {
    let conn = state.db.connect().await?;
    let (pending, shared_link) = if let Some(link) = &auth.shared_link {
        let mut rows = conn
            .query(
                &format!("SELECT {PENDING_COLUMNS} FROM asset_upload WHERE id = ?1 AND ownerId = ?2 AND sharedLinkId = ?3"),
                vec![
                    turso::Value::Text(id.to_string()),
                    turso::Value::Text(auth.user.id.clone()),
                    turso::Value::Text(link.id.clone()),
                ],
            )
            .await?;
        (rows.next().await?, Some(link))
    } else {
        let mut rows = conn
            .query(
                &format!(
                    "SELECT {PENDING_COLUMNS} FROM asset_upload WHERE id = ?1 AND ownerId = ?2"
                ),
                vec![
                    turso::Value::Text(id.to_string()),
                    turso::Value::Text(auth.user.id.clone()),
                ],
            )
            .await?;
        (rows.next().await?, None)
    };
    if let Some(row) = pending {
        return Ok(Some(UploadLookup::Pending(pending_from_row(&row)?)));
    }
    let mut rows = conn
        .query(
            "SELECT id, ownerId, originalPath, checksum, fileModifiedAt, createdAt FROM asset WHERE id = ?1 AND ownerId = ?2",
            vec![
                turso::Value::Text(id.to_string()),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    if let Some(link) = shared_link {
        let allowed = if let Some(album_id) = &link.album_id {
            let mut check = conn
                .query(
                    "SELECT 1 FROM album_asset WHERE albumId = ?1 AND assetId = ?2",
                    vec![
                        turso::Value::Text(album_id.clone()),
                        turso::Value::Text(id.to_string()),
                    ],
                )
                .await?;
            check.next().await?.is_some()
        } else {
            let mut check = conn
                .query(
                    "SELECT 1 FROM shared_link_asset WHERE sharedLinkId = ?1 AND assetId = ?2",
                    vec![
                        turso::Value::Text(link.id.clone()),
                        turso::Value::Text(id.to_string()),
                    ],
                )
                .await?;
            check.next().await?.is_some()
        };
        if !allowed {
            return Ok(None);
        }
    }
    Ok(Some(UploadLookup::Completed(CompletedUpload {
        id: text(&row, 0)?,
        path: text(&row, 2)?,
        created_at: text(&row, 5)?,
    })))
}

async fn find_pending_by_checksum(
    state: &AppState,
    owner_id: &str,
    checksum: &[u8],
) -> ApiResult<Option<PendingUpload>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            &format!(
                "SELECT {PENDING_COLUMNS} FROM asset_upload WHERE ownerId = ?1 AND checksum = ?2"
            ),
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Blob(checksum.to_vec()),
            ],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(pending_from_row(&row)?)),
        None => Ok(None),
    }
}

async fn find_existing_asset_id(
    state: &AppState,
    owner_id: &str,
    checksum: &[u8],
) -> ApiResult<Option<String>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id FROM asset WHERE ownerId = ?1 AND checksum = ?2 AND libraryId IS NULL LIMIT 1",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Blob(checksum.to_vec()),
            ],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(text(&row, 0)?)),
        None => Ok(None),
    }
}

async fn file_offset(path: &Path) -> i64 {
    tokio::fs::metadata(path)
        .await
        .map(|metadata| metadata.len() as i64)
        .unwrap_or(0)
}

async fn cancel_pending(state: &AppState, upload: &PendingUpload) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM asset_upload WHERE id = ?1",
        vec![turso::Value::Text(upload.id.clone())],
    )
    .await?;
    let _ = tokio::fs::remove_file(crate::media_path::resolve_path(state, &upload.path)).await;
    if let Some(sidecar) = &upload.sidecar_path {
        let _ = tokio::fs::remove_file(crate::media_path::resolve_path(state, sidecar)).await;
    }
    let now = auth::now_iso();
    conn.execute(
        "UPDATE user SET quotaUsageInBytes = MAX(0, quotaUsageInBytes - ?1), updatedAt = ?2, updateId = ?3 WHERE id = ?4",
        vec![
            turso::Value::Integer(upload.size),
            turso::Value::Text(now),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(upload.owner_id.clone()),
        ],
    )
    .await?;
    let _ = state;
    Ok(())
}

async fn validate_live_photo(
    state: &AppState,
    auth: &CurrentAuth,
    target_id: &str,
) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT type FROM asset WHERE id = ?1 AND ownerId = ?2 AND deletedAt IS NULL",
            vec![
                turso::Value::Text(target_id.to_string()),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    if rows.next().await?.is_none() {
        return Err(ApiError::BadRequest(
            "Not found or no asset.update access".to_string(),
        ));
    }
    Ok(())
}

async fn write_body(
    body: Body,
    path: &Path,
    append: bool,
    notify: Option<&Arc<Notify>>,
) -> Result<i64, String> {
    let mut options = tokio::fs::OpenOptions::new();
    options.create(true).write(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    let mut file = options
        .open(path)
        .await
        .map_err(|error| format!("Unable to open upload file: {error}"))?;
    let mut stream = body.into_data_stream();
    let mut written = 0i64;
    loop {
        let next = match notify {
            Some(notify) => tokio::select! {
                biased;
                _ = notify.notified() => {
                    panic!("upload request aborted");
                }
                chunk = stream.next() => chunk,
            },
            None => stream.next().await,
        };
        match next {
            Some(Ok(chunk)) => {
                file.write_all(&chunk)
                    .await
                    .map_err(|error| format!("Unable to write upload data: {error}"))?;
                file.flush()
                    .await
                    .map_err(|error| format!("Unable to flush upload data: {error}"))?;
                written += chunk.len() as i64;
            }
            Some(Err(error)) => return Err(format!("Unable to read request body: {error}")),
            None => break,
        }
    }
    file.flush()
        .await
        .map_err(|error| format!("Unable to flush upload data: {error}"))?;
    Ok(written)
}

pub async fn start_upload(
    State(state): State<AppState>,
    auth: CurrentAuth,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(error) = auth.require_permission("asset.upload") {
        return error.into_response();
    }
    let config = match crate::routes_config::current_config(&state).await {
        Ok(config) => config,
        Err(error) => return error.into_response(),
    };
    let limits = UploadLimits::from_config(&config);
    let base_limit = limits.header(0);
    let version = header_int(&headers, "upload-draft-interop-version");
    let supported = version.is_none_or(|value| (6..=11).contains(&value));
    let complete_header = header_value(&headers, "upload-complete").map(str::to_string);
    let complete_value = match &complete_header {
        Some(value) => match structured_bool(value) {
            Some(value) => Some(value),
            None => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    json!({ "message": "Validation failed" }),
                    Some(false),
                    Some(&base_limit),
                );
            }
        },
        None => None,
    };
    let is_resumable = supported && complete_value.is_some();
    let is_complete = !supported || complete_value.unwrap_or(true);
    let content_length = header_int(&headers, "content-length").unwrap_or(0);
    let upload_length_header = header_int(&headers, "upload-length");
    let upload_length = upload_length_header.or(if is_complete {
        Some(content_length)
    } else {
        None
    });
    let asset_data = match parse_asset_data(&headers) {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let checksum = match parse_repr_digest(&headers) {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let error_complete = Some(false);
    let Some(upload_length) = upload_length else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "message": "Upload length must be known and within the upload limits" }),
            error_complete,
            Some(&base_limit),
        );
    };
    if let Some(min_size) = limits.min_size {
        if !is_complete && upload_length < min_size {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({ "message": "Upload length must be known and within the upload limits" }),
                error_complete,
                Some(&base_limit),
            );
        }
    }
    if let Some(max_size) = limits.max_size {
        if upload_length > max_size {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({ "message": "Upload length must be known and within the upload limits" }),
                error_complete,
                Some(&base_limit),
            );
        }
    }
    if (is_complete && upload_length != content_length)
        || (!is_complete && content_length > upload_length)
    {
        return inconsistent_length(error_complete, Some(&base_limit));
    }
    if auth.shared_link.is_none() {
        match find_existing_asset_id(&state, &auth.user.id, &checksum).await {
            Ok(Some(id)) => {
                let complete = if is_resumable { Some(true) } else { None };
                return json_response(
                    StatusCode::OK,
                    json!({ "id": id, "status": "duplicate" }),
                    complete,
                    Some(&base_limit),
                );
            }
            Ok(None) => {}
            Err(error) => return error.into_response(),
        }
    }
    if let Some(target_id) = &asset_data.live_photo_video_id {
        if let Err(error) = validate_live_photo(&state, &auth, target_id).await {
            return error.into_response();
        }
    }

    let existing = match find_pending_by_checksum(&state, &auth.user.id, &checksum).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    if let Some(existing) = existing {
        if let Some(link) = &auth.shared_link {
            if existing.shared_link_id.as_deref() != Some(link.id.as_str()) {
                return json_response(
                    StatusCode::CONFLICT,
                    json!({ "message": "Another upload of this file is in progress" }),
                    None,
                    None,
                );
            }
        }
        let key = request_key(&auth, &existing.id);
        abort_active(&key);
        let lock = upload_lock(&existing.id).await;
        let _guard = lock.lock().await;
        if existing.size != upload_length {
            if let Err(error) = cancel_pending(&state, &existing).await {
                return error.into_response();
            }
            return inconsistent_length(error_complete, Some(&base_limit));
        }
        let path = crate::media_path::resolve_path(&state, &existing.path);
        if let Some(parent) = path.parent() {
            if let Err(error) = tokio::fs::create_dir_all(parent).await {
                return ApiError::Internal(format!("Unable to create upload directory: {error}"))
                    .into_response();
            }
        }
        let written = match write_body(body, &path, false, None).await {
            Ok(value) => value,
            Err(message) => return ApiError::Internal(message).into_response(),
        };
        if written != content_length {
            if let Err(error) = cancel_pending(&state, &existing).await {
                return error.into_response();
            }
            return inconsistent_length(error_complete, Some(&base_limit));
        }
        if is_complete {
            return match finish_upload(state, auth, existing, Some(checksum)).await {
                Ok((id, status)) => json_response(
                    StatusCode::OK,
                    json!({ "id": id, "status": status }),
                    if is_resumable { Some(true) } else { None },
                    Some(&base_limit),
                ),
                Err(error) => error.into_response(),
            };
        }
        let mut response = StatusCode::CREATED.into_response();
        set_header(
            &mut response,
            "location",
            format!("/api/uploads/{}", existing.id),
        );
        set_common_headers(&mut response, Some(false), Some(&base_limit));
        return response;
    }

    let id = uuid::Uuid::new_v4().to_string();
    let extension = crate::routes_assets::extension(&asset_data.original_file_name);
    let folder = state
        .config
        .media_location
        .join("upload")
        .join(&auth.user.id);
    let path = folder.join(format!("{id}{extension}"));
    let logical_path = crate::media_path::logical_path(&state, &path);
    if !crate::routes_assets::is_supported_media(&asset_data.original_file_name) {
        return ApiError::BadRequest(format!(
            "{} is an unsupported file type",
            asset_data.original_file_name
        ))
        .into_response();
    }
    if let Some(quota) = auth.user.quota_size_in_bytes {
        if auth.user.quota_usage_in_bytes + upload_length > quota {
            return ApiError::BadRequest("Quota has been exceeded!".to_string()).into_response();
        }
    }
    if let Err(error) = tokio::fs::create_dir_all(&folder).await {
        return ApiError::Internal(format!("Unable to create upload directory: {error}"))
            .into_response();
    }
    let now = auth::now_iso();
    let conn = match state.db.connect().await {
        Ok(conn) => conn,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = conn
        .execute(
            "INSERT INTO asset_upload (id, ownerId, sharedLinkId, originalFileName, fileCreatedAt, fileModifiedAt, isFavorite, visibility, livePhotoVideoId, iCloudId, checksum, path, size, sidecarPath, createdAt, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, ?14, ?14, ?15)",
            vec![
                turso::Value::Text(id.clone()),
                turso::Value::Text(auth.user.id.clone()),
                auth.shared_link
                    .as_ref()
                    .map(|link| turso::Value::Text(link.id.clone()))
                    .unwrap_or(turso::Value::Null),
                turso::Value::Text(asset_data.original_file_name.clone()),
                turso::Value::Text(asset_data.file_created_at.clone()),
                turso::Value::Text(asset_data.file_modified_at.clone()),
                turso::Value::Integer(i64::from(asset_data.is_favorite)),
                turso::Value::Text(asset_data.visibility.clone()),
                asset_data
                    .live_photo_video_id
                    .clone()
                    .map(turso::Value::Text)
                    .unwrap_or(turso::Value::Null),
                asset_data
                    .icloud_id
                    .clone()
                    .map(turso::Value::Text)
                    .unwrap_or(turso::Value::Null),
                turso::Value::Blob(checksum.clone()),
                turso::Value::Text(logical_path.clone()),
                turso::Value::Integer(upload_length),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await
    {
        let message = error.to_string();
        if message.to_ascii_lowercase().contains("unique") {
            return json_response(
                StatusCode::CONFLICT,
                json!({ "message": "Another upload of this file is in progress" }),
                None,
                None,
            );
        }
        return ApiError::from(error).into_response();
    }
    if let Err(error) = conn
        .execute(
            "UPDATE user SET quotaUsageInBytes = quotaUsageInBytes + ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
            vec![
                turso::Value::Integer(upload_length),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await
    {
        return ApiError::from(error).into_response();
    }
    let pending = PendingUpload {
        id: id.clone(),
        owner_id: auth.user.id.clone(),
        shared_link_id: auth.shared_link.as_ref().map(|link| link.id.clone()),
        original_file_name: asset_data.original_file_name.clone(),
        file_created_at: asset_data.file_created_at.clone(),
        file_modified_at: asset_data.file_modified_at.clone(),
        is_favorite: asset_data.is_favorite,
        visibility: asset_data.visibility.clone(),
        live_photo_video_id: asset_data.live_photo_video_id.clone(),
        icloud_id: asset_data.icloud_id.clone(),
        checksum: checksum.clone(),
        path: logical_path.clone(),
        size: upload_length,
        sidecar_path: None,
        created_at: now.clone(),
    };
    let written = match write_body(body, &path, false, None).await {
        Ok(value) => value,
        Err(message) => {
            let _ = cancel_pending(&state, &pending).await;
            return ApiError::Internal(message).into_response();
        }
    };
    if written != content_length {
        let _ = cancel_pending(&state, &pending).await;
        return inconsistent_length(error_complete, Some(&base_limit));
    }
    if is_complete {
        return match finish_upload(state, auth, pending, Some(checksum)).await {
            Ok((id, status)) => json_response(
                StatusCode::OK,
                json!({ "id": id, "status": status }),
                if is_resumable { Some(true) } else { None },
                Some(&base_limit),
            ),
            Err(error) => error.into_response(),
        };
    }
    let mut response = StatusCode::CREATED.into_response();
    set_header(&mut response, "location", format!("/api/uploads/{id}"));
    set_common_headers(&mut response, Some(false), Some(&base_limit));
    response
}

async fn complete_pending(
    state: &AppState,
    auth: &CurrentAuth,
    upload: PendingUpload,
    expected_checksum: Option<Vec<u8>>,
) -> ApiResult<(String, String)> {
    let physical_path = crate::media_path::resolve_path(state, &upload.path);
    let bytes = tokio::fs::read(&physical_path)
        .await
        .map_err(|_| ApiError::Internal("Unable to read upload file".to_string()))?;
    let actual = Sha1::digest(&bytes).to_vec();
    let expected = expected_checksum.unwrap_or_else(|| upload.checksum.clone());
    if actual != expected || actual != upload.checksum {
        let _ = cancel_pending(state, &upload).await;
        return Err(ApiError::BadRequest(
            "File on server does not match provided checksum".to_string(),
        ));
    }
    if let Some(existing_id) =
        find_existing_asset_id(state, &upload.owner_id, &upload.checksum).await?
    {
        if existing_id != upload.id {
            let _ = cancel_pending(state, &upload).await;
            crate::routes_assets::attach_shared_link(state, auth, &existing_id).await?;
            return Ok((existing_id, "duplicate".to_string()));
        }
    }
    let conn = state.db.connect().await?;
    let mut meta = crate::metadata::extract_metadata(
        &bytes,
        &physical_path,
        &upload.original_file_name,
    );
    let sidecar_bytes = match &upload.sidecar_path {
        Some(path) => tokio::fs::read(crate::media_path::resolve_path(state, path)).await.ok(),
        None => None,
    };
    if let Some(sidecar) = &sidecar_bytes {
        if let Some(rating) = crate::routes_assets::extract_xmp_rating(sidecar) {
            meta.rating = Some(rating);
        }
    }
    let fallback_created = upload.file_created_at.clone();
    let file_created_at = meta.file_created_at.clone().unwrap_or(fallback_created);
    let local_date_time = meta
        .local_date_time
        .clone()
        .unwrap_or_else(|| upload.file_created_at.clone());
    let sidewards = matches!(meta.orientation.as_deref(), Some("5" | "6" | "7" | "8"));
    let (width, height) = if sidewards {
        (meta.height, meta.width)
    } else {
        (meta.width, meta.height)
    };
    let linked_motion = match &upload.live_photo_video_id {
        Some(target_id) => {
            let mut rows = conn
                .query(
                    "SELECT type FROM asset WHERE id = ?1 AND ownerId = ?2 AND deletedAt IS NULL",
                    vec![
                        turso::Value::Text(target_id.clone()),
                        turso::Value::Text(upload.owner_id.clone()),
                    ],
                )
                .await?;
            match rows.next().await? {
                Some(row) if text(&row, 0)? == "VIDEO" => Some(target_id.clone()),
                _ => None,
            }
        }
        None => None,
    };
    let now = auth::now_iso();
    let asset_type = crate::routes_assets::asset_type_for(&upload.original_file_name);
    let update_id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO asset (id, ownerId, type, originalPath, fileCreatedAt, fileModifiedAt, isFavorite, duration, checksum, checksumAlgorithm, livePhotoVideoId, updatedAt, createdAt, originalFileName, thumbhash, isOffline, libraryId, isExternal, deletedAt, localDateTime, stackId, duplicateId, status, updateId, visibility, width, height, isEdited) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, 'sha1', ?9, ?10, ?11, ?12, NULL, 0, NULL, 0, NULL, ?13, NULL, NULL, 'active', ?14, ?15, ?16, ?17, 0)",
        vec![
            turso::Value::Text(upload.id.clone()),
            turso::Value::Text(upload.owner_id.clone()),
            turso::Value::Text(asset_type.to_string()),
            turso::Value::Text(upload.path.clone()),
            turso::Value::Text(file_created_at.clone()),
            turso::Value::Text(upload.file_modified_at.clone()),
            turso::Value::Integer(i64::from(upload.is_favorite)),
            turso::Value::Blob(upload.checksum.clone()),
            linked_motion
                .clone()
                .map(turso::Value::Text)
                .unwrap_or(turso::Value::Null),
            turso::Value::Text(now.clone()),
            turso::Value::Text(upload.created_at.clone()),
            turso::Value::Text(upload.original_file_name.clone()),
            turso::Value::Text(local_date_time.clone()),
            turso::Value::Text(update_id),
            turso::Value::Text(upload.visibility.clone()),
            width.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            height.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
        ],
    )
    .await?;
    crate::routes_assets::insert_asset_exif_row(&conn, &upload.id, &meta, bytes.len() as i64, &now)
        .await?;
    crate::routes_assets::upsert_asset_keyframes(&conn, &upload.id, &meta).await?;
    crate::text_index::refresh_asset(&conn, &upload.id).await?;
    if let Some(sidecar_path) = &upload.sidecar_path {
        conn.execute(
            "INSERT OR IGNORE INTO asset_file (id, assetId, createdAt, updatedAt, type, path, updateId, isEdited, isProgressive, isTransparent) VALUES (?1, ?2, ?3, ?4, 'sidecar', ?5, ?6, 0, 0, 0)",
            vec![
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(upload.id.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(sidecar_path.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
    }
    if let Some(icloud_id) = &upload.icloud_id {
        conn.execute(
            "INSERT INTO asset_metadata (assetId, key, value, updateId, updatedAt) VALUES (?1, 'mobile-app', ?2, ?3, ?4)
             ON CONFLICT(assetId, key) DO UPDATE SET value = excluded.value, updateId = excluded.updateId, updatedAt = excluded.updatedAt",
            vec![
                turso::Value::Text(upload.id.clone()),
                turso::Value::Text(json!({ "iCloudId": icloud_id }).to_string()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(now.clone()),
            ],
        )
        .await?;
    }
    let mut extra_quota = 0i64;
    if let Some(video) = meta.motion_video.clone() {
        let parent = physical_path
            .parent()
            .unwrap_or_else(|| Path::new("."));
        if let Some((motion_id, is_new)) = crate::routes_assets::create_motion_asset(
            state,
            &conn,
            &upload.owner_id,
            &upload.original_file_name,
            &video,
            &file_created_at,
            &upload.file_modified_at,
            &local_date_time,
            parent,
            &now,
        )
        .await?
        {
            if is_new {
                extra_quota += video.len() as i64;
            }
            conn.execute(
                "UPDATE asset SET livePhotoVideoId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                vec![
                    turso::Value::Text(motion_id),
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(upload.id.clone()),
                ],
            )
            .await?;
        }
    }
    if extra_quota > 0 {
        conn.execute(
            "UPDATE user SET quotaUsageInBytes = quotaUsageInBytes + ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
            vec![
                turso::Value::Integer(extra_quota),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(upload.owner_id.clone()),
            ],
        )
        .await?;
    }
    conn.execute(
        "DELETE FROM asset_upload WHERE id = ?1",
        vec![turso::Value::Text(upload.id.clone())],
    )
    .await?;
    crate::routes_assets::attach_shared_link(state, auth, &upload.id).await?;
    if let Some(motion_id) = &linked_motion {
        let changed = conn.execute(
            "UPDATE asset SET visibility = 'hidden', updatedAt = ?1, updateId = ?2 WHERE id = ?3 AND visibility = 'timeline'",
            vec![
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(motion_id.clone()),
            ],
        );
        if changed.await.is_ok() {
            state
                .realtime
                .publish("on_asset_hidden", Value::String(motion_id.clone()));
        }
    }
    let _ = crate::jobs::mark_metadata_extracted(state, &upload.id).await;
    let _ = crate::jobs::enqueue(
        state,
        "thumbnailGeneration",
        "AssetGenerateThumbnails",
        json!({ "id": upload.id }),
    )
    .await;
    if let Some(asset) = crate::routes_assets::get_asset_row(state, &upload.id).await? {
        if let Ok(body) = crate::routes_assets::asset_json(state, &asset, Some(auth)).await {
            state.realtime.publish("on_upload_success", body);
        }
    }
    Ok((upload.id, "created".to_string()))
}

async fn finish_upload(
    state: AppState,
    auth: CurrentAuth,
    upload: PendingUpload,
    expected_checksum: Option<Vec<u8>>,
) -> ApiResult<(String, String)> {
    complete_pending(&state, &auth, upload, expected_checksum).await
}

pub async fn resume_upload(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(error) = auth.require_permission("asset.upload") {
        return error.into_response();
    }
    if header_value(&headers, "content-encoding").is_some() {
        let mut response = json_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({ "message": "content-encoding is not allowed when appending" }),
            Some(false),
            None,
        );
        set_header(&mut response, "upload-complete", "?0");
        return response;
    }
    let content_type_ok = header_value(&headers, "content-type")
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/partial-upload")
        })
        .unwrap_or(false);
    if !content_type_ok {
        return json_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({ "message": "content-type must be application/partial-upload when appending" }),
            Some(false),
            None,
        );
    }
    let upload_offset = match header_int(&headers, "upload-offset") {
        Some(value) if value >= 0 => value,
        _ => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({ "message": "Validation failed" }),
                Some(false),
                None,
            );
        }
    };
    let upload_complete = match header_value(&headers, "upload-complete").and_then(structured_bool)
    {
        Some(value) => value,
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({ "message": "Validation failed" }),
                Some(false),
                None,
            );
        }
    };
    let upload_length_header = header_int(&headers, "upload-length");
    let content_length = header_int(&headers, "content-length").unwrap_or(0);
    let key = request_key(&auth, &id);
    let _active = register_active(&key);
    let lock = upload_lock(&id).await;
    let _guard = lock.lock().await;
    let lookup = match lookup_upload(&state, &auth, &id).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let Some(lookup) = lookup else {
        return ApiError::NotFound("Asset not found".to_string()).into_response();
    };
    let upload = match lookup {
        UploadLookup::Completed(completed) => {
            return json_response(
                StatusCode::OK,
                json!({ "id": completed.id, "status": "duplicate" }),
                Some(true),
                None,
            );
        }
        UploadLookup::Pending(upload) => upload,
    };
    let physical_path = crate::media_path::resolve_path(&state, &upload.path);
    let expected_offset = file_offset(&physical_path).await;
    if expected_offset != upload_offset {
        return offset_mismatch(expected_offset, upload_offset);
    }
    let new_offset = upload_offset + content_length;
    if upload_length_header.is_some_and(|length| length != upload.size)
        || new_offset > upload.size
        || (upload_complete && new_offset != upload.size)
    {
        if let Err(error) = cancel_pending(&state, &upload).await {
            return error.into_response();
        }
        return inconsistent_length(Some(false), None);
    }
    let path = physical_path;
    let written = match write_body(body, &path, true, Some(&_active.notify)).await {
        Ok(value) => value,
        Err(message) => return ApiError::Internal(message).into_response(),
    };
    if written != content_length {
        if let Err(error) = cancel_pending(&state, &upload).await {
            return error.into_response();
        }
        return inconsistent_length(Some(false), None);
    }
    if !upload_complete {
        let mut response = StatusCode::NO_CONTENT.into_response();
        set_header(&mut response, "upload-offset", new_offset);
        set_common_headers(&mut response, Some(false), None);
        return response;
    }
    match complete_pending(&state, &auth, upload, None).await {
        Ok((id, status)) => json_response(
            StatusCode::OK,
            json!({ "id": id, "status": status }),
            Some(true),
            None,
        ),
        Err(error) => error.into_response(),
    }
}

pub async fn upload_sidecar(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
    body: Body,
) -> Response {
    if let Err(error) = auth.require_permission("asset.upload") {
        return error.into_response();
    }
    let lock = upload_lock(&id).await;
    let _guard = lock.lock().await;
    let lookup = match lookup_upload(&state, &auth, &id).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let Some(lookup) = lookup else {
        return ApiError::NotFound("Asset not found".to_string()).into_response();
    };
    let upload = match lookup {
        UploadLookup::Completed(_) => {
            return ApiError::BadRequest("Upload is already complete".to_string()).into_response();
        }
        UploadLookup::Pending(upload) => upload,
    };
    let bytes = match to_bytes(body, 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return ApiError::BadRequest(format!("Unable to read sidecar: {error}"))
                .into_response();
        }
    };
    let sidecar_path = format!("{}.xmp", upload.path);
    let physical_sidecar_path = crate::media_path::resolve_path(&state, &sidecar_path);
    if let Err(error) = tokio::fs::write(&physical_sidecar_path, &bytes).await {
        return ApiError::Internal(format!("Unable to write sidecar: {error}")).into_response();
    }
    let conn = match state.db.connect().await {
        Ok(conn) => conn,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = conn
        .execute(
            "UPDATE asset_upload SET sidecarPath = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
            vec![
                turso::Value::Text(sidecar_path),
                turso::Value::Text(auth::now_iso()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(upload.id),
            ],
        )
        .await
    {
        return ApiError::from(error).into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

pub async fn cancel_upload(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(error) = auth.require_permission("asset.upload") {
        return error.into_response();
    }
    let key = request_key(&auth, &id);
    abort_active(&key);
    let lock = upload_lock(&id).await;
    let _guard = lock.lock().await;
    let lookup = match lookup_upload(&state, &auth, &id).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let Some(lookup) = lookup else {
        return ApiError::NotFound("Asset not found".to_string()).into_response();
    };
    match lookup {
        UploadLookup::Completed(_) => {
            ApiError::BadRequest("Upload is already complete".to_string()).into_response()
        }
        UploadLookup::Pending(upload) => {
            if let Err(error) = cancel_pending(&state, &upload).await {
                return error.into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }
    }
}

pub async fn get_upload_status(
    State(state): State<AppState>,
    auth: CurrentAuth,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(error) = auth.require_permission("asset.upload") {
        return error.into_response();
    }
    let config = match crate::routes_config::current_config(&state).await {
        Ok(config) => config,
        Err(error) => return error.into_response(),
    };
    let limits = UploadLimits::from_config(&config);
    let key = request_key(&auth, &id);
    abort_active(&key);
    let lock = upload_lock(&id).await;
    let _guard = lock.lock().await;
    let lookup = match lookup_upload(&state, &auth, &id).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let Some(lookup) = lookup else {
        return ApiError::NotFound("Asset not found".to_string()).into_response();
    };
    let (offset, length, complete, created_at) = match lookup {
        UploadLookup::Pending(upload) => (
            file_offset(&crate::media_path::resolve_path(&state, &upload.path)).await,
            upload.size,
            false,
            upload.created_at,
        ),
        UploadLookup::Completed(completed) => {
            let size = file_offset(&crate::media_path::resolve_path(&state, &completed.path)).await;
            (size, size, true, completed.created_at)
        }
    };
    let limit = limits.header(upload_age(&created_at));
    let mut response = StatusCode::NO_CONTENT.into_response();
    set_header(&mut response, "upload-offset", offset);
    set_header(&mut response, "upload-length", length);
    set_common_headers(&mut response, Some(complete), Some(&limit));
    set_header(&mut response, "cache-control", "no-store");
    response
}

pub async fn get_upload_options(State(state): State<AppState>) -> Response {
    let config = match crate::routes_config::current_config(&state).await {
        Ok(config) => config,
        Err(error) => return error.into_response(),
    };
    let limits = UploadLimits::from_config(&config);
    let mut response = StatusCode::OK.into_response();
    set_header(&mut response, "accept-patch", "application/partial-upload");
    set_header(&mut response, "upload-limit", limits.header(0));
    response
}
