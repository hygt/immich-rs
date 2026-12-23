#![allow(dead_code)]

use axum::Json;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::db::{self, integer, opt_integer, opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub const SALT_ROUNDS: u32 = 10;

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub fn parse_iso(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub fn hash_password(password: &str) -> ApiResult<String> {
    bcrypt::hash(password, SALT_ROUNDS)
        .map_err(|error| ApiError::Internal(format!("Unable to hash password: {error}")))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    bcrypt::verify(password, hash).unwrap_or(false)
}

#[derive(Clone, Debug)]
pub struct SharedLinkAuth {
    pub id: String,
    pub user_id: String,
    pub album_id: Option<String>,
    pub allow_upload: bool,
    pub allow_download: bool,
    pub show_exif: bool,
}

pub struct CurrentAuth {
    pub user: UserRow,
    pub api_key_permissions: Option<Vec<String>>,
    pub session_id: Option<String>,
    pub shared_link: Option<SharedLinkAuth>,
}

impl CurrentAuth {
    pub fn require_admin(&self) -> ApiResult<()> {
        if self.shared_link.is_some() {
            return Err(ApiError::Forbidden("Forbidden".to_string()));
        }
        if !self.user.is_admin {
            return Err(ApiError::Forbidden("Forbidden".to_string()));
        }
        Ok(())
    }

    pub fn require_permission(&self, permission: &str) -> ApiResult<()> {
        if let Some(link) = &self.shared_link {
            if permission == "asset.upload" {
                if !link.allow_upload {
                    return Err(ApiError::Forbidden("Forbidden".to_string()));
                }
                return Ok(());
            }
            if permission == "asset.download" && !link.allow_download {
                return Err(ApiError::Forbidden("Forbidden".to_string()));
            }
            return Ok(());
        }
        if let Some(permissions) = &self.api_key_permissions {
            if !permissions
                .iter()
                .any(|item| item == "all" || item == permission)
            {
                return Err(ApiError::Forbidden(format!(
                    "Missing required permission: {permission}"
                )));
            }
        }
        Ok(())
    }
}

impl FromRequestParts<AppState> for CurrentAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let headers = &parts.headers;
        let query = parts.uri.query().unwrap_or("");

        let share_key =
            header_string(headers, "x-immich-share-key").or_else(|| query_param(query, "key"));
        if let Some(key) = share_key {
            let token = cookie_value(headers, "immich_shared_link_token")
                .or_else(|| header_string(headers, "x-immich-shared-link-token"));
            return validate_shared_link(state, "key", &key, token.as_deref()).await;
        }
        let share_slug =
            header_string(headers, "x-immich-share-slug").or_else(|| query_param(query, "slug"));
        if let Some(slug) = share_slug {
            let token = cookie_value(headers, "immich_shared_link_token")
                .or_else(|| header_string(headers, "x-immich-shared-link-token"));
            return validate_shared_link(state, "slug", &slug, token.as_deref()).await;
        }

        let explicit = bearer_token(headers)
            .or_else(|| header_string(headers, "x-immich-user-token"))
            .or_else(|| header_string(headers, "x-immich-session-token"))
            .or_else(|| query_param(query, "sessionKey"));
        let session = explicit.or_else(|| cookie_value(headers, "immich_access_token"));
        if let Some(token) = session {
            return validate_session(state, &token).await;
        }

        if let Some(key) =
            header_string(headers, "x-api-key").or_else(|| query_param(query, "apiKey"))
        {
            return validate_api_key(state, &key).await;
        }

        Err(ApiError::Unauthorized(
            "Authentication required".to_string(),
        ))
    }
}

pub async fn authenticate_headers(
    state: &AppState,
    headers: &HeaderMap,
) -> ApiResult<CurrentAuth> {
    let session = bearer_token(headers)
        .or_else(|| header_string(headers, "x-immich-user-token"))
        .or_else(|| header_string(headers, "x-immich-session-token"))
        .or_else(|| cookie_value(headers, "immich_access_token"));
    if let Some(token) = session {
        return validate_session(state, &token).await;
    }
    if let Some(key) = header_string(headers, "x-api-key") {
        return validate_api_key(state, &key).await;
    }
    Err(ApiError::Unauthorized(
        "Authentication required".to_string(),
    ))
}

pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get("authorization")?.to_str().ok()?;
    let (kind, token) = value.split_once(' ')?;
    if kind.eq_ignore_ascii_case("bearer") {
        Some(token.to_string())
    } else {
        None
    }
}

pub fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let header = headers.get("cookie")?.to_str().ok()?;
    for part in header.split(';') {
        let part = part.trim();
        if let Some((key, value)) = part.split_once('=')
            && key.trim() == name
            && !value.is_empty()
        {
            return Some(value.to_string());
        }
    }
    None
}

fn decode_query_value(value: &str) -> String {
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
    String::from_utf8_lossy(&out).into_owned()
}

pub fn query_param(query: &str, name: &str) -> Option<String> {
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == name && !value.is_empty() {
            return Some(decode_query_value(value));
        }
    }
    None
}

pub async fn validate_shared_link(
    state: &AppState,
    field: &str,
    value: &str,
    token: Option<&str>,
) -> ApiResult<CurrentAuth> {
    let conn = state.db.connect().await?;
    let sql = if field == "key" {
        "SELECT id, userId, albumId, allowUpload, allowDownload, showExif, expiresAt, password FROM shared_link WHERE key = ?1"
    } else {
        "SELECT id, userId, albumId, allowUpload, allowDownload, showExif, expiresAt, password FROM shared_link WHERE slug = ?1"
    };
    let mut rows = conn
        .query(sql, vec![turso::Value::Text(value.to_string())])
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Invalid share key".to_string()))?;
    if let Some(expires_at) = opt_text(&row, 6)? {
        if parse_iso(&expires_at) <= Utc::now() {
            return Err(ApiError::Unauthorized("Invalid share key".to_string()));
        }
    }
    let link_id = text(&row, 0)?;
    let user_id = text(&row, 1)?;
    let album_id = opt_text(&row, 2)?;
    let allow_upload = db::bool_int(&row, 3)?;
    let allow_download = db::bool_int(&row, 4)?;
    let show_exif = db::bool_int(&row, 5)?;
    let password = opt_text(&row, 7)?;
    let user = get_user_by_id(state, &user_id, false)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Invalid share key".to_string()))?;
    if let Some(album_id) = &album_id {
        let mut album_rows = conn
            .query(
                "SELECT 1 FROM album WHERE id = ?1 AND deletedAt IS NULL",
                vec![turso::Value::Text(album_id.clone())],
            )
            .await?;
        if album_rows.next().await?.is_none() {
            return Err(ApiError::Unauthorized("Invalid share key".to_string()));
        }
    }
    if password.is_some() && token != Some(link_id.as_str()) {
        return Err(ApiError::Unauthorized("Password required".to_string()));
    }
    Ok(CurrentAuth {
        user,
        api_key_permissions: None,
        session_id: None,
        shared_link: Some(SharedLinkAuth {
            id: link_id,
            user_id,
            album_id,
            allow_upload,
            allow_download,
            show_exif,
        }),
    })
}

pub async fn validate_session(state: &AppState, token: &str) -> ApiResult<CurrentAuth> {
    let conn = state.db.connect().await?;
    let hashed = hash_token(token);
    let mut rows = conn
        .query(
            "SELECT id, userId, expiresAt, pinExpiresAt FROM session WHERE token = ?1",
            vec![turso::Value::Blob(hashed)],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Invalid user token".to_string()))?;
    let session_id = text(&row, 0)?;
    if let Some(expires_at) = opt_text(&row, 2)? {
        if parse_iso(&expires_at) <= Utc::now() {
            return Err(ApiError::Unauthorized("Invalid user token".to_string()));
        }
    }
    let user_id = text(&row, 1)?;
    let user = get_user_by_id(state, &user_id, false)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Invalid user token".to_string()))?;
    Ok(CurrentAuth {
        user,
        api_key_permissions: None,
        session_id: Some(session_id),
        shared_link: None,
    })
}

pub async fn validate_api_key(state: &AppState, key: &str) -> ApiResult<CurrentAuth> {
    let conn = state.db.connect().await?;
    let hashed = hash_token(key);
    let mut rows = conn
        .query(
            "SELECT userId, permissions FROM api_key WHERE key = ?1",
            vec![turso::Value::Blob(hashed)],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Invalid API key".to_string()))?;
    let user_id = text(&row, 0)?;
    let permissions: Vec<String> = serde_json::from_str(&text(&row, 1)?).unwrap_or_default();
    let user = get_user_by_id(state, &user_id, false)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Invalid API key".to_string()))?;
    Ok(CurrentAuth {
        user,
        api_key_permissions: Some(permissions),
        session_id: None,
        shared_link: None,
    })
}

#[derive(Clone, Debug)]
pub struct UserRow {
    pub id: String,
    pub email: String,
    pub password: Option<String>,
    pub pin_code: Option<String>,
    pub created_at: String,
    pub profile_image_path: String,
    pub is_admin: bool,
    pub should_change_password: bool,
    pub avatar_color: Option<String>,
    pub deleted_at: Option<String>,
    pub oauth_id: Option<String>,
    pub updated_at: String,
    pub storage_label: Option<String>,
    pub name: String,
    pub quota_size_in_bytes: Option<i64>,
    pub quota_usage_in_bytes: i64,
    pub status: String,
    pub profile_changed_at: String,
    pub update_id: String,
    pub cluster_group_id: String,
}

pub const USER_COLUMNS: &str = "id, email, password, pinCode, createdAt, profileImagePath, isAdmin, shouldChangePassword, avatarColor, deletedAt, oauthId, updatedAt, storageLabel, name, quotaSizeInBytes, quotaUsageInBytes, status, profileChangedAt, updateId, clusterGroupId";

impl UserRow {
    pub fn from_row(row: &turso::Row) -> ApiResult<Self> {
        Ok(Self {
            id: text(row, 0)?,
            email: text(row, 1)?,
            password: opt_text(row, 2)?,
            pin_code: opt_text(row, 3)?,
            created_at: text(row, 4)?,
            profile_image_path: text(row, 5)?,
            is_admin: db::bool_int(row, 6)?,
            should_change_password: db::bool_int(row, 7)?,
            avatar_color: opt_text(row, 8)?,
            deleted_at: opt_text(row, 9)?,
            oauth_id: opt_text(row, 10)?,
            updated_at: text(row, 11)?,
            storage_label: opt_text(row, 12)?,
            name: text(row, 13)?,
            quota_size_in_bytes: opt_integer(row, 14)?,
            quota_usage_in_bytes: integer(row, 15)?,
            status: text(row, 16)?,
            profile_changed_at: text(row, 17)?,
            update_id: text(row, 18)?,
            cluster_group_id: text(row, 19)?,
        })
    }
}

fn email_to_avatar_color(email: &str) -> String {
    const COLORS: [&str; 11] = [
        "primary", "pink", "red", "yellow", "blue", "green", "purple", "orange", "gray", "amber",
        "primary",
    ];
    let sum: u32 = email.chars().map(|c| c as u32).sum();
    COLORS[(sum as usize) % COLORS.len()].to_string()
}

impl UserRow {
    pub fn to_user_response(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "email": self.email,
            "profileImagePath": self.profile_image_path,
            "avatarColor": self.avatar_color.clone().unwrap_or_else(|| email_to_avatar_color(&self.email)),
            "profileChangedAt": self.profile_changed_at,
        })
    }

    pub fn to_admin_response(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "email": self.email,
            "profileImagePath": self.profile_image_path,
            "avatarColor": self.avatar_color.clone().unwrap_or_else(|| email_to_avatar_color(&self.email)),
            "profileChangedAt": self.profile_changed_at,
            "clusterGroupId": self.cluster_group_id,
            "storageLabel": self.storage_label,
            "shouldChangePassword": self.should_change_password,
            "isAdmin": self.is_admin,
            "createdAt": self.created_at,
            "deletedAt": self.deleted_at,
            "updatedAt": self.updated_at,
            "oauthId": self.oauth_id.clone().unwrap_or_default(),
            "quotaSizeInBytes": self.quota_size_in_bytes,
            "quotaUsageInBytes": self.quota_usage_in_bytes,
            "status": self.status,
            "license": Value::Null,
        })
    }
}

pub async fn get_user_by_id(
    state: &AppState,
    id: &str,
    with_deleted: bool,
) -> ApiResult<Option<UserRow>> {
    let conn = state.db.connect().await?;
    let sql = if with_deleted {
        format!("SELECT {USER_COLUMNS} FROM user WHERE id = ?1")
    } else {
        format!("SELECT {USER_COLUMNS} FROM user WHERE id = ?1 AND deletedAt IS NULL")
    };
    let mut rows = conn
        .query(sql, vec![turso::Value::Text(id.to_string())])
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(UserRow::from_row(&row)?)),
        None => Ok(None),
    }
}

pub async fn get_user_by_email(state: &AppState, email: &str) -> ApiResult<Option<UserRow>> {
    let conn = state.db.connect().await?;
    let sql = format!("SELECT {USER_COLUMNS} FROM user WHERE email = ?1 AND deletedAt IS NULL");
    let mut rows = conn
        .query(sql, vec![turso::Value::Text(email.to_ascii_lowercase())])
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(UserRow::from_row(&row)?)),
        None => Ok(None),
    }
}

pub async fn create_user_internal(state: &AppState, payload: CreateUser) -> ApiResult<UserRow> {
    if get_user_by_email(state, &payload.email).await?.is_some() {
        return Err(ApiError::BadRequest("Email is not available".to_string()));
    }
    let conn = state.db.connect().await?;
    if !payload.is_admin {
        let mut rows = conn
            .query(
                "SELECT id FROM user WHERE isAdmin = 1 AND deletedAt IS NULL LIMIT 1",
                (),
            )
            .await?;
        if rows.next().await?.is_none() {
            return Err(ApiError::BadRequest(
                "The first registered account must the administrator.".to_string(),
            ));
        }
    }
    let now = now_iso();
    let user_id = uuid::Uuid::new_v4().to_string();
    let cluster_group_id = uuid::Uuid::new_v4().to_string();
    let update_id = uuid::Uuid::new_v4().to_string();
    let password_hash = match payload.password {
        Some(password) if !password.is_empty() => Some(hash_password(&password)?),
        _ => None,
    };
    if !payload.is_admin && password_hash.is_none() {
        return Err(ApiError::BadRequest("password is required".to_string()));
    }
    let storage_label = payload
        .storage_label
        .filter(|value| !value.is_empty())
        .map(|value| sanitize_filename(&value));
    conn.execute(
        "INSERT INTO cluster_group (id, name, createdAt, updatedAt, updateId) VALUES (?1, NULL, ?2, ?3, ?4)",
        vec![
            turso::Value::Text(cluster_group_id.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(update_id.clone()),
        ],
    )
    .await?;
    let pin_code = match payload.pin_code {
        Some(pin) if !pin.is_empty() => Some(hash_password(&pin)?),
        _ => None,
    };
    let should_change_password = payload.should_change_password.unwrap_or(true);
    let status = "active";
    let avatar_color = payload.avatar_color;
    let name = payload.name.unwrap_or_default();
    let email = payload.email.to_ascii_lowercase();
    conn.execute(
        "INSERT INTO user (id, email, password, pinCode, createdAt, profileImagePath, isAdmin, shouldChangePassword, avatarColor, deletedAt, oauthId, updatedAt, storageLabel, name, quotaSizeInBytes, quotaUsageInBytes, status, profileChangedAt, updateId, clusterGroupId)
         VALUES (?1, ?2, ?3, ?4, ?5, '', ?6, ?7, ?8, NULL, NULL, ?9, ?10, ?11, ?12, 0, ?13, ?14, ?15, ?16)",
        vec![
            turso::Value::Text(user_id.clone()),
            turso::Value::Text(email),
            password_hash.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            pin_code.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            turso::Value::Text(now.clone()),
            turso::Value::Integer(i64::from(payload.is_admin)),
            turso::Value::Integer(i64::from(should_change_password)),
            avatar_color.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            turso::Value::Text(now.clone()),
            storage_label.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            turso::Value::Text(name),
            payload.quota_size_in_bytes.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            turso::Value::Text(status.to_string()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(update_id),
            turso::Value::Text(cluster_group_id),
        ],
    )
    .await?;

    if payload.is_admin {
        set_system_metadata(state, "setup", &json!({ "isComplete": true })).await?;
    }

    get_user_by_id(state, &user_id, true)
        .await?
        .ok_or_else(|| ApiError::Internal("User creation failed".to_string()))
}

pub struct CreateUser {
    pub email: String,
    pub password: Option<String>,
    pub name: Option<String>,
    pub is_admin: bool,
    pub should_change_password: Option<bool>,
    pub storage_label: Option<String>,
    pub quota_size_in_bytes: Option<i64>,
    pub avatar_color: Option<String>,
    pub pin_code: Option<String>,
}

fn sanitize_filename(value: &str) -> String {
    value
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '/' | '\\' | '?' | '%' | '*' | ':' | '|' | '"' | '<' | '>' | '\0'
            )
        })
        .collect()
}

pub async fn get_user_metadata(
    state: &AppState,
    user_id: &str,
    key: &str,
) -> ApiResult<Option<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT value FROM user_metadata WHERE userId = ?1 AND key = ?2",
            vec![
                turso::Value::Text(user_id.to_string()),
                turso::Value::Text(key.to_string()),
            ],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(
            serde_json::from_str(&text(&row, 0)?).unwrap_or(Value::Null),
        )),
        None => Ok(None),
    }
}

pub async fn upsert_user_metadata(
    state: &AppState,
    user_id: &str,
    key: &str,
    value: &Value,
) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let now = now_iso();
    let update_id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO user_metadata (userId, key, value, updateId, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(userId, key) DO UPDATE SET value = excluded.value, updateId = excluded.updateId, updatedAt = excluded.updatedAt",
        vec![
            turso::Value::Text(user_id.to_string()),
            turso::Value::Text(key.to_string()),
            turso::Value::Text(value.to_string()),
            turso::Value::Text(update_id),
            turso::Value::Text(now),
        ],
    )
    .await?;
    Ok(())
}

pub async fn get_system_metadata(state: &AppState, key: &str) -> ApiResult<Option<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT value FROM system_metadata WHERE key = ?1",
            vec![turso::Value::Text(key.to_string())],
        )
        .await?;
    match rows.next().await? {
        Some(row) => Ok(Some(
            serde_json::from_str(&text(&row, 0)?).unwrap_or(Value::Null),
        )),
        None => Ok(None),
    }
}

pub async fn set_system_metadata(state: &AppState, key: &str, value: &Value) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO system_metadata (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        vec![
            turso::Value::Text(key.to_string()),
            turso::Value::Text(value.to_string()),
        ],
    )
    .await?;
    Ok(())
}

pub async fn delete_system_metadata(state: &AppState, key: &str) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM system_metadata WHERE key = ?1",
        vec![turso::Value::Text(key.to_string())],
    )
    .await?;
    Ok(())
}

pub async fn create_session(state: &AppState, user_id: &str) -> ApiResult<(String, String)> {
    let token = random_token();
    let hashed = hash_token(&token);
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_iso();
    let update_id = uuid::Uuid::new_v4().to_string();
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO session (id, token, createdAt, updatedAt, expiresAt, userId, parentId, deviceType, deviceOS, appVersion, updateId, isPendingSyncReset, pinExpiresAt, oauthSid, oauthBearerToken)
         VALUES (?1, ?2, ?3, ?4, NULL, ?5, NULL, '', '', NULL, ?6, 0, NULL, NULL, NULL)",
        vec![
            turso::Value::Text(id.clone()),
            turso::Value::Blob(hashed),
            turso::Value::Text(now.clone()),
            turso::Value::Text(now),
            turso::Value::Text(user_id.to_string()),
            turso::Value::Text(update_id),
        ],
    )
    .await?;
    Ok((token, id))
}

pub fn user_login_response(user: &UserRow, access_token: &str, is_onboarded: bool) -> Value {
    json!({
        "accessToken": access_token,
        "userId": user.id,
        "userEmail": user.email,
        "name": user.name,
        "profileImagePath": user.profile_image_path,
        "isAdmin": user.is_admin,
        "shouldChangePassword": user.should_change_password,
        "isOnboarded": is_onboarded,
    })
}

pub async fn is_onboarded(state: &AppState, user_id: &str) -> ApiResult<bool> {
    let metadata = get_user_metadata(state, user_id, "onboarding").await?;
    Ok(metadata
        .and_then(|value| value.get("isOnboarded").and_then(Value::as_bool))
        .unwrap_or(false))
}

pub fn json_ok(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}
