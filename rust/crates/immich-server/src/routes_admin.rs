use std::path::PathBuf;

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

fn backups_dir(state: &AppState) -> PathBuf {
    state.config.media_location.join("backups")
}

fn valid_backup_name(filename: &str) -> bool {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return false;
    }
    filename
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.'))
        && (filename.ends_with(".sql")
            || filename.ends_with(".sql.gz")
            || filename.ends_with(".sqlite3")
            || filename.ends_with(".db"))
}

pub struct BackupAccess {
    maintenance: bool,
    user: Option<auth::CurrentAuth>,
}

impl BackupAccess {
    fn require(&self, permission: &str) -> ApiResult<()> {
        if self.maintenance {
            return Ok(());
        }
        if let Some(user) = &self.user {
            user.require_admin()?;
            user.require_permission(permission)?;
        }
        Ok(())
    }
}

impl FromRequestParts<AppState> for BackupAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if crate::maintenance::is_active(state).await? {
            if crate::maintenance::authenticated_username(state, &parts.headers)
                .await?
                .is_some()
            {
                return Ok(Self {
                    maintenance: true,
                    user: None,
                });
            }
        }
        let user = auth::authenticate_headers(state, &parts.headers).await?;
        Ok(Self {
            maintenance: false,
            user: Some(user),
        })
    }
}

pub async fn list_database_backups(
    State(state): State<AppState>,
    access: BackupAccess,
) -> ApiResult<Json<Value>> {
    access.require("maintenance")?;
    let dir = backups_dir(&state);
    let mut entries = Vec::new();
    if let Ok(read_dir) = std::fs::read_dir(&dir) {
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !valid_backup_name(&name) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            entries.push((name, metadata.len()));
        }
    }
    entries.sort_by(|left, right| {
        let left_uploaded = left.0.starts_with("uploaded-");
        let right_uploaded = right.0.starts_with("uploaded-");
        left_uploaded
            .cmp(&right_uploaded)
            .then_with(|| left.0.cmp(&right.0))
    });
    entries.reverse();
    let backups = entries
        .into_iter()
        .map(|(filename, filesize)| {
            json!({
                "filename": filename,
                "filesize": filesize as i64,
                "timezone": "UTC",
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "backups": backups })))
}

pub async fn download_database_backup(
    State(state): State<AppState>,
    access: BackupAccess,
    Path(filename): Path<String>,
) -> ApiResult<Response> {
    access.require("backup.download")?;
    if !valid_backup_name(&filename) {
        return Err(ApiError::BadRequest("Invalid backup name!".to_string()));
    }
    let path = backups_dir(&state).join(&filename);
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::NotFound("Not found".to_string()))?;
    let content_type = if filename.ends_with(".gz") {
        "application/gzip"
    } else if filename.ends_with(".sql") {
        "application/sql"
    } else {
        "application/octet-stream"
    };
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "private, no-cache, no-transform")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .body(Body::from(bytes))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(response)
}

pub async fn delete_database_backup(
    State(state): State<AppState>,
    access: BackupAccess,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    access.require("backup.delete")?;
    let backups = body
        .get("backups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for backup in &backups {
        let Some(filename) = backup.as_str() else {
            return Err(ApiError::BadRequest("Invalid backup name!".to_string()));
        };
        if !valid_backup_name(filename) {
            return Err(ApiError::BadRequest("Invalid backup name!".to_string()));
        }
    }
    let dir = backups_dir(&state);
    for backup in backups {
        if let Some(filename) = backup.as_str() {
            let _ = tokio::fs::remove_file(dir.join(filename)).await;
        }
    }
    Ok(EmptyResponse(StatusCode::OK))
}

pub async fn upload_database_backup(
    State(state): State<AppState>,
    access: BackupAccess,
    mut multipart: Multipart,
) -> ApiResult<EmptyResponse> {
    access.require("backup.upload")?;
    let mut filename = None;
    let mut data: Option<Vec<u8>> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::BadRequest(format!("Invalid multipart form: {error}")))?
    {
        if field.name() == Some("file") {
            filename = field.file_name().map(ToString::to_string);
            data = Some(
                field
                    .bytes()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?
                    .to_vec(),
            );
        } else {
            let _ = field.bytes().await;
        }
    }
    let Some(filename) = filename else {
        return Err(ApiError::BadRequest("Invalid backup name!".to_string()));
    };
    let basename = std::path::Path::new(&filename)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    if !valid_backup_name(basename) {
        return Err(ApiError::BadRequest("Invalid backup name!".to_string()));
    }
    let Some(data) = data else {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    };
    let dir = backups_dir(&state);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let target = dir.join(format!("uploaded-{basename}"));
    tokio::fs::write(&target, data)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(EmptyResponse(StatusCode::CREATED))
}

async fn has_admin(state: &AppState) -> ApiResult<bool> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query("SELECT COUNT(*) FROM user WHERE isAdmin = 1", ())
        .await?;
    let count = match rows.next().await? {
        Some(row) => crate::db::integer(&row, 0)?,
        None => 0,
    };
    Ok(count > 0)
}

fn maintenance_cookie(token: &str) -> String {
    format!("immich_maintenance_token={token}; Path=/; HttpOnly; SameSite=Lax")
}

fn created_with_cookie(token: Option<&str>, body: Option<Value>) -> Response {
    let (body, has_body) = match body {
        Some(value) => (Body::from(value.to_string()), true),
        None => (Body::empty(), false),
    };
    let mut builder = Response::builder().status(StatusCode::CREATED);
    if has_body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(token) = token {
        builder = builder.header(header::SET_COOKIE, maintenance_cookie(token));
    }
    builder.body(body).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn start_database_restore(
    State(state): State<AppState>,
) -> ApiResult<Response> {
    if has_admin(&state).await? {
        return Err(ApiError::BadRequest(
            "Admin setup is not available".to_string(),
        ));
    }
    let token = crate::maintenance::start_action(
        &state,
        "select_database_restore",
        "admin",
    )
    .await?;
    Ok(created_with_cookie(Some(&token), None))
}

pub async fn maintenance_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let full = crate::maintenance::authenticated_username(&state, &headers)
        .await?
        .is_some();
    Ok(Json(crate::maintenance::current_status(&state, full).await?))
}

pub async fn maintenance_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Response> {
    let status = crate::maintenance::load(&state).await?;
    if !status.active {
        return Err(ApiError::BadRequest("Not in maintenance mode".to_string()));
    }
    let token = body
        .get("token")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| auth::cookie_value(&headers, "immich_maintenance_token"));
    let Some(token) = token else {
        return Err(ApiError::Unauthorized("Missing JWT Token".to_string()));
    };
    let Some(username) = crate::maintenance::validate_token(&state, &token).await? else {
        return Err(ApiError::Unauthorized("Invalid JWT Token".to_string()));
    };
    Ok(created_with_cookie(
        Some(&token),
        Some(json!({ "username": username })),
    ))
}

async fn issue_token_for_current(state: &AppState) -> ApiResult<String> {
    let status = crate::maintenance::load(state).await?;
    if !status.active || status.secret.is_empty() {
        return Ok(String::new());
    }
    let header = json!({ "alg": "HS256", "typ": "JWT" });
    let payload = json!({ "username": status.username, "iat": chrono::Utc::now().timestamp() });
    use base64::Engine as _;
    let header_part = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(header.to_string().as_bytes());
    let payload_part = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(payload.to_string().as_bytes());
    let signing_input = format!("{header_part}.{payload_part}");
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(status.secret.as_bytes());
    hasher.update(b".");
    hasher.update(signing_input.as_bytes());
    let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(hasher.finalize());
    Ok(format!("{signing_input}.{signature}"))
}

pub async fn set_maintenance_mode(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Response> {
    let maintenance_status = crate::maintenance::load(&state).await?;
    let maintenance_user = if maintenance_status.active {
        crate::maintenance::authenticated_username(&state, &headers).await?
    } else {
        None
    };
    let normal_user = if maintenance_user.is_none() {
        let auth = auth::authenticate_headers(&state, &headers).await?;
        auth.require_admin()?;
        auth.require_permission("maintenance")?;
        Some(auth)
    } else {
        None
    };
    let action = body
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let allowed = ["start", "end", "select_database_restore", "restore_database", "rollback"];
    if !allowed.contains(&action) {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    match action {
        "end" => {
            crate::maintenance::end(&state).await?;
            Ok((StatusCode::CREATED, ()).into_response())
        }
        "start" => {
            if maintenance_user.is_some() {
                return Ok((StatusCode::CREATED, ()).into_response());
            }
            let username = normal_user
                .as_ref()
                .map(|auth| auth.user.name.clone())
                .unwrap_or_else(|| "Immich Admin".to_string());
            let token = crate::maintenance::start_action(&state, "start", &username).await?;
            Ok(created_with_cookie(Some(&token), None))
        }
        "select_database_restore" => {
            let username = if let Some(username) = &maintenance_user {
                username.clone()
            } else {
                normal_user
                    .as_ref()
                    .map(|auth| auth.user.name.clone())
                    .unwrap_or_else(|| "Immich Admin".to_string())
            };
            if maintenance_status.active {
                crate::maintenance::update_action(
                    &state,
                    "select_database_restore",
                    None,
                    None,
                    None,
                )
                .await?;
                let token = issue_token_for_current(&state).await?;
                Ok(created_with_cookie(Some(&token), None))
            } else {
                let token = crate::maintenance::start_action(
                    &state,
                    "select_database_restore",
                    &username,
                )
                .await?;
                Ok(created_with_cookie(Some(&token), None))
            }
        }
        "restore_database" => {
            let filename = body
                .get("restoreBackupFilename")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?
                .to_string();
            if !valid_backup_name(&filename) {
                return Err(ApiError::BadRequest("Invalid backup name!".to_string()));
            }
            let username = if let Some(username) = &maintenance_user {
                username.clone()
            } else {
                normal_user
                    .as_ref()
                    .map(|auth| auth.user.name.clone())
                    .unwrap_or_else(|| "Immich Admin".to_string())
            };
            let token = if maintenance_status.active {
                crate::maintenance::update_action(
                    &state,
                    "restore_database",
                    Some("backup"),
                    Some(0),
                    None,
                )
                .await?;
                issue_token_for_current(&state).await?
            } else {
                let token =
                    crate::maintenance::start_action(&state, "restore_database", &username).await?;
                crate::maintenance::update_action(
                    &state,
                    "restore_database",
                    Some("backup"),
                    Some(0),
                    None,
                )
                .await?;
                token
            };
            let state_clone = state.clone();
            tokio::spawn(async move {
                if let Err(error) = restore_task(state_clone.clone(), filename).await {
                    tracing::error!("Database restore failed: {}", error.message());
                    let _ = crate::maintenance::update_action(
                        &state_clone,
                        "restore_database",
                        Some("error"),
                        None,
                        Some(error.message().to_string()),
                    )
                    .await;
                }
            });
            Ok(created_with_cookie(Some(&token), None))
        }
        "rollback" => Err(ApiError::BadRequest(
            "Rollback is not available".to_string(),
        )),
        _ => Err(ApiError::BadRequest("Validation failed".to_string())),
    }
}

fn count_entries(folder: &std::path::Path) -> i64 {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name() != ".immich")
        .count() as i64
}

pub async fn detect_install(
    State(state): State<AppState>,
    access: BackupAccess,
) -> ApiResult<Json<Value>> {
    access.require("maintenance")?;
    let folders = ["encoded-video", "library", "upload", "profile", "thumbs", "backups"];
    let mut storage = Vec::new();
    for folder in folders {
        let path = state.config.media_location.join(folder);
        let _ = std::fs::create_dir_all(&path);
        let marker = path.join(".immich");
        let mut readable = false;
        let mut writable = false;
        if std::fs::read_to_string(&marker).is_ok() {
            readable = true;
            if std::fs::write(&marker, format!("{}", chrono::Utc::now().timestamp_millis())).is_ok() {
                writable = true;
            }
        } else if std::fs::write(&marker, format!("{}", chrono::Utc::now().timestamp_millis())).is_ok() {
            readable = true;
            writable = true;
        }
        storage.push(json!({
            "folder": folder,
            "files": count_entries(&path),
            "readable": readable,
            "writable": writable,
        }));
    }
    Ok(Json(json!({ "storage": storage })))
}

pub async fn create_database_backup_with_prefix(
    state: &AppState,
    prefix: &str,
) -> ApiResult<String> {
    let dir = backups_dir(state);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%S");
    let version = env!("CARGO_PKG_VERSION");
    let filename = format!("{prefix}immich-db-backup-{timestamp}-v{version}-turso.sqlite3");
    let target = dir.join(&filename);
    let temp = dir.join(format!(".{filename}.tmp"));
    let _ = tokio::fs::remove_file(&temp).await;
    let conn = state.db.connect().await?;
    let escaped = temp.to_string_lossy().replace('\'', "''");
    let vacuum_sql = format!("VACUUM INTO '{escaped}'");
    let vacuum = conn.execute(&vacuum_sql, ()).await;
    if vacuum.is_err() {
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").await;
    }
    drop(conn);
    if vacuum.is_err() {
        let bytes = tokio::fs::read(&state.config.database_path)
            .await
            .map_err(|error| ApiError::Internal(format!("Unable to read database file: {error}")))?;
        tokio::fs::write(&temp, bytes)
            .await
            .map_err(|error| ApiError::Internal(format!("Unable to write backup: {error}")))?;
    }
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", temp.display()));
        let _ = tokio::fs::remove_file(sidecar).await;
    }
    tokio::fs::rename(&temp, &target)
        .await
        .map_err(|error| ApiError::Internal(format!("Unable to finalize backup: {error}")))?;
    cleanup_database_backups(state, &dir).await?;
    Ok(filename)
}

pub async fn create_database_backup(state: &AppState) -> ApiResult<String> {
    create_database_backup_with_prefix(state, "").await
}

async fn cleanup_database_backups(state: &AppState, dir: &std::path::Path) -> ApiResult<()> {
    let config = crate::routes_config::current_config(state).await?;
    let keep = config
        .pointer("/backup/database/keepLastAmount")
        .and_then(Value::as_u64)
        .unwrap_or(14) as usize;
    let mut routine = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("immich-db-backup-") && name.ends_with(".sqlite3") {
                routine.push(name);
            }
        }
    }
    routine.sort();
    routine.reverse();
    for name in routine.into_iter().skip(keep) {
        let _ = std::fs::remove_file(dir.join(name));
    }
    Ok(())
}

pub async fn backup_job(state: &AppState) -> ApiResult<()> {
    match create_database_backup(state).await {
        Ok(filename) => {
            tracing::info!("Database backup created: {filename}");
            Ok(())
        }
        Err(error) => Err(error),
    }
}

async fn restore_task(state: AppState, filename: String) -> ApiResult<()> {
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    crate::maintenance::update_action(
        &state,
        "restore_database",
        Some("backup"),
        Some(5),
        None,
    )
    .await?;
    let backup_path = backups_dir(&state).join(&filename);
    if !backup_path.is_file() {
        return Err(ApiError::BadRequest("Invalid backup name!".to_string()));
    }
    let restore_point = create_database_backup_with_prefix(&state, "restore-point-").await?;
    let restore_point_path = backups_dir(&state).join(&restore_point);
    crate::maintenance::update_action(
        &state,
        "restore_database",
        Some("restore"),
        Some(20),
        None,
    )
    .await?;
    let temp_path = state
        .config
        .database_path
        .with_extension(format!("restore-tmp-{}", uuid::Uuid::new_v4()));
    let result = restore_from_file(&state, &backup_path, &temp_path, &restore_point_path).await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&restore_point_path).await;
    } else {
        let _ = tokio::fs::remove_file(&restore_point_path).await;
    }
    result
}

async fn restore_from_file(
    state: &AppState,
    backup_path: &std::path::Path,
    temp_path: &std::path::Path,
    restore_point_path: &std::path::Path,
) -> ApiResult<()> {
    let bytes = tokio::fs::read(backup_path)
        .await
        .map_err(|error| ApiError::Internal(format!("Unable to read backup: {error}")))?;
    tokio::fs::write(temp_path, &bytes)
        .await
        .map_err(|error| ApiError::Internal(format!("Unable to stage backup: {error}")))?;
    let wal = PathBuf::from(format!("{}-wal", temp_path.display()));
    let shm = PathBuf::from(format!("{}-shm", temp_path.display()));
    let temp_string = temp_path.to_string_lossy().to_string();
    let validation = validate_backup_file(&temp_string, &bytes).await;
    let validation = match validation {
        Ok(()) => true,
        Err(message) => {
            let _ = tokio::fs::remove_file(temp_path).await;
            let _ = tokio::fs::remove_file(&wal).await;
            let _ = tokio::fs::remove_file(&shm).await;
            crate::maintenance::update_action(
                state,
                "restore_database",
                Some("error"),
                None,
                Some(message.clone()),
            )
            .await?;
            tracing::warn!("Database restore validation failed: {message}");
            return Ok(());
        }
    };
    if !validation {
        return Ok(());
    }
    crate::maintenance::update_action(
        state,
        "restore_database",
        Some("migrations"),
        Some(85),
        None,
    )
    .await?;
    let live_path = state.config.database_path.clone();
    {
        let conn = state.db.connect().await?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").await;
    }
    let live_wal = PathBuf::from(format!("{}-wal", live_path.display()));
    let live_shm = PathBuf::from(format!("{}-shm", live_path.display()));
    let _ = tokio::fs::remove_file(&live_wal).await;
    let _ = tokio::fs::remove_file(&live_shm).await;
    tokio::fs::rename(temp_path, &live_path)
        .await
        .map_err(|error| ApiError::Internal(format!("Unable to replace database: {error}")))?;
    if let Err(error) = state.db.reopen_from(&live_path).await {
        let _ = tokio::fs::copy(restore_point_path, &live_path).await;
        let _ = state.db.reopen_from(&live_path).await;
        crate::maintenance::update_action(
            state,
            "restore_database",
            Some("error"),
            None,
            Some(format!("Database restore failed: {}", error.message())),
        )
        .await?;
        return Ok(());
    }
    if !has_admin(state).await.unwrap_or(false) {
        let _ = tokio::fs::copy(restore_point_path, &live_path).await;
        let _ = state.db.reopen_from(&live_path).await;
        crate::maintenance::update_action(
            state,
            "restore_database",
            Some("error"),
            None,
            Some("Server health check failed, no admin exists.".to_string()),
        )
        .await?;
        return Ok(());
    }
    {
        let conn = state.db.connect().await?;
        let now = auth::now_iso();
        conn.execute(
            "UPDATE job_queue SET status = 'completed', completedAt = ?1, updatedAt = ?1 WHERE status = 'active' AND name = 'DatabaseBackup'",
            vec![turso::Value::Text(now.clone())],
        )
        .await?;
        conn.execute(
            "UPDATE job_queue SET status = 'waiting', startedAt = NULL, updatedAt = ?1 WHERE status = 'active'",
            vec![turso::Value::Text(now)],
        )
        .await?;
    }
    crate::maintenance::end(state).await?;
    Ok(())
}

async fn validate_backup_file(temp_path: &str, bytes: &[u8]) -> Result<(), String> {
    let db = match crate::db::Db::open(temp_path).await {
        Ok(db) => db,
        Err(error) => {
            if let Ok(text) = std::str::from_utf8(bytes) {
                let trimmed = text.trim();
                if !trimmed.is_empty() && trimmed.len() < 4096 {
                    return Err(trimmed.to_string());
                }
            }
            return Err(format!("Invalid database backup: {}", error.message()));
        }
    };
    let conn = db
        .connect()
        .await
        .map_err(|error| format!("Invalid database backup: {}", error.message()))?;
    let admin_count = {
        let mut rows = conn
            .query("SELECT COUNT(*) FROM user WHERE isAdmin = 1", ())
            .await
            .map_err(|error| format!("Invalid database backup: {error}"))?;
        match rows.next().await {
            Ok(Some(row)) => crate::db::integer(&row, 0).unwrap_or(0),
            _ => 0,
        }
    };
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").await;
    drop(conn);
    drop(db);
    if admin_count == 0 {
        return Err("Server health check failed, no admin exists.".to_string());
    }
    Ok(())
}
