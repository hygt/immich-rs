use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::auth::{
    self, CreateUser, CurrentAuth, create_session, delete_system_metadata, get_user_by_email,
    hash_password, is_onboarded, random_token, user_login_response, verify_password,
};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::routes_server::{json_with_cookies, validate_email};
use crate::state::AppState;

#[derive(serde::Deserialize)]
pub struct LoginDto {
    pub email: String,
    pub password: String,
}

pub async fn login(
    State(state): State<AppState>,
    ApiJson(dto): ApiJson<LoginDto>,
) -> ApiResult<Response> {
    if !crate::routes_config::password_login_enabled(&state).await? {
        return Err(ApiError::Unauthorized(
            "Password login has been disabled".to_string(),
        ));
    }
    validate_email(&dto.email)?;
    let user = get_user_by_email(&state, &dto.email)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Incorrect email or password".to_string()))?;
    let Some(hash) = user.password.as_deref() else {
        return Err(ApiError::Unauthorized(
            "Incorrect email or password".to_string(),
        ));
    };
    if !verify_password(&dto.password, hash) {
        return Err(ApiError::Unauthorized(
            "Incorrect email or password".to_string(),
        ));
    }
    let (token, _session_id) = create_session(&state, &user.id).await?;
    let onboarded = is_onboarded(&state, &user.id).await?;
    let body = user_login_response(&user, &token, onboarded);
    Ok(json_with_cookies(StatusCode::CREATED, body, &token))
}

pub async fn logout(State(state): State<AppState>, auth: CurrentAuth) -> ApiResult<Response> {
    if let Some(session_id) = &auth.session_id {
        let conn = state.db.connect().await?;
        conn.execute(
            "DELETE FROM session WHERE id = ?1",
            vec![turso::Value::Text(session_id.clone())],
        )
        .await?;
    }
    let body = json!({ "successful": true, "redirectUri": "/auth/login?autoLaunch=0" });
    let mut response = (StatusCode::OK, Json(body)).into_response();
    for cookie in [
        "immich_access_token=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax",
        "immich_auth_type=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax",
        "immich_is_authenticated=; Path=/; Max-Age=0; SameSite=Lax",
    ] {
        if let Ok(value) = header::HeaderValue::from_str(cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

pub async fn validate_token(_auth: CurrentAuth) -> Json<Value> {
    Json(json!({ "authStatus": true }))
}

pub async fn auth_status(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    let mut expires_at = Value::Null;
    let mut pin_expires_at = Value::Null;
    let mut is_elevated = false;
    if let Some(session_id) = &auth.session_id {
        let conn = state.db.connect().await?;
        let mut rows = conn
            .query(
                "SELECT expiresAt, pinExpiresAt FROM session WHERE id = ?1",
                vec![turso::Value::Text(session_id.clone())],
            )
            .await?;
        if let Some(row) = rows.next().await? {
            expires_at = crate::db::opt_text(&row, 0)?
                .map(Value::String)
                .unwrap_or(Value::Null);
            let pin = crate::db::opt_text(&row, 1)?;
            if let Some(pin) = pin {
                is_elevated = auth::parse_iso(&pin) > chrono::Utc::now();
                pin_expires_at = Value::String(pin);
            }
        }
    }
    let mut body = json!({
        "pinCode": auth.user.pin_code.is_some(),
        "password": auth.user.password.is_some(),
        "isElevated": is_elevated,
    });
    if !expires_at.is_null() {
        body["expiresAt"] = expires_at;
    }
    if !pin_expires_at.is_null() {
        body["pinExpiresAt"] = pin_expires_at;
    }
    Ok(Json(body))
}

#[derive(serde::Deserialize)]
pub struct ChangePasswordDto {
    pub password: String,
    pub new_password: Option<String>,
    #[serde(rename = "newPassword")]
    pub new_password_snake: Option<String>,
    #[serde(rename = "invalidateSessions", default)]
    pub invalidate_sessions: bool,
}

pub async fn change_password(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(dto): ApiJson<ChangePasswordDto>,
) -> ApiResult<Json<Value>> {
    let new_password = dto
        .new_password
        .or(dto.new_password_snake)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    if new_password.len() < 8 {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    let Some(hash) = auth.user.password.as_deref() else {
        return Err(ApiError::BadRequest("Wrong password".to_string()));
    };
    if !verify_password(&dto.password, hash) {
        return Err(ApiError::BadRequest("Wrong password".to_string()));
    }
    let new_hash = hash_password(&new_password)?;
    let now = auth::now_iso();
    let update_id = uuid::Uuid::new_v4().to_string();
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE user SET password = ?1, shouldChangePassword = 0, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
        vec![
            turso::Value::Text(new_hash),
            turso::Value::Text(now),
            turso::Value::Text(update_id),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;
    if dto.invalidate_sessions {
        if let Some(session_id) = &auth.session_id {
            conn.execute(
                "DELETE FROM session WHERE userId = ?1 AND id != ?2",
                vec![
                    turso::Value::Text(auth.user.id.clone()),
                    turso::Value::Text(session_id.clone()),
                ],
            )
            .await?;
        }
    }
    let user = auth::get_user_by_id(&state, &auth.user.id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    Ok(Json(user.to_admin_response()))
}

pub async fn create_code(
    auth: CurrentAuth,
    State(_state): State<AppState>,
) -> ApiResult<Json<Value>> {
    if auth.session_id.is_none() {
        return Err(ApiError::BadRequest(
            "This endpoint can only be used with a session token".to_string(),
        ));
    }
    let code = random_token();
    Ok(Json(json!({ "code": code })))
}

pub async fn exchange_code(
    State(state): State<AppState>,
    ApiJson(dto): ApiJson<Value>,
) -> ApiResult<Response> {
    let _ = dto.get("code").and_then(Value::as_str);
    let _ = state;
    Err(ApiError::Unauthorized("Invalid code".to_string()))
}

pub async fn status_stub(auth: CurrentAuth) -> ApiResult<EmptyResponse> {
    let _ = auth;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn admin_unlink_all(auth: CurrentAuth) -> ApiResult<EmptyResponse> {
    auth.require_admin()?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn update_onboarding(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_admin()?;
    let is_onboarded = body
        .get("isOnboarded")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    auth::set_system_metadata(
        &state,
        "admin-onboarding",
        &json!({ "isOnboarded": is_onboarded }),
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn get_admin_onboarding(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    let value = auth::get_system_metadata(&state, "admin-onboarding").await?;
    Ok(Json(
        value.unwrap_or_else(|| json!({ "isOnboarded": false })),
    ))
}

pub async fn reverse_geocoding_state(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    let value = auth::get_system_metadata(&state, "reverse-geocoding-state").await?;
    Ok(Json(value.unwrap_or_else(|| {
        json!({
            "lastUpdate": auth::now_iso(),
            "lastImportFileName": "cities500.txt"
        })
    })))
}

pub async fn version_check_state(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    let value = auth::get_system_metadata(&state, "version-check-state").await?;
    Ok(Json(value.unwrap_or_else(
        || json!({ "checkedAt": null, "releaseVersion": null }),
    )))
}

pub async fn clear_session_metadata(state: &AppState) -> ApiResult<()> {
    let _ = delete_system_metadata(state, "license").await;
    Ok(())
}

pub async fn create_user_admin(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_admin()?;
    auth.require_permission("adminUser.create")?;
    let payload = parse_create_user(&body)?;
    if payload.password.as_deref().unwrap_or("").is_empty() {
        return Err(ApiError::BadRequest("password is required".to_string()));
    }
    let user = auth::create_user_internal(&state, payload).await?;
    Ok((StatusCode::CREATED, Json(user.to_admin_response())))
}

fn parse_create_user(body: &Value) -> ApiResult<CreateUser> {
    let email = body
        .get("email")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?
        .to_ascii_lowercase();
    validate_email(&email)?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    if name.is_none() {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    Ok(CreateUser {
        email,
        password: body
            .get("password")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        name,
        is_admin: body
            .get("isAdmin")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        should_change_password: body.get("shouldChangePassword").and_then(Value::as_bool),
        storage_label: body
            .get("storageLabel")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        quota_size_in_bytes: body.get("quotaSizeInBytes").and_then(Value::as_i64),
        avatar_color: body
            .get("avatarColor")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        pin_code: body
            .get("pinCode")
            .and_then(Value::as_str)
            .map(ToString::to_string),
    })
}

pub async fn list_users_admin(
    State(state): State<AppState>,
    auth: CurrentAuth,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.read")?;
    let query = query.unwrap_or_default();
    let with_deleted = crate::auth::query_param(&query, "withDeleted")
        .map(|value| matches!(value.as_str(), "true" | "1"))
        .unwrap_or(false);
    let filter_id = crate::auth::query_param(&query, "id");
    let conn = state.db.connect().await?;
    let sql = format!(
        "SELECT {} FROM user {} {} ORDER BY createdAt DESC",
        crate::auth::USER_COLUMNS,
        if with_deleted {
            ""
        } else {
            "WHERE deletedAt IS NULL"
        },
        if filter_id.is_some() {
            if with_deleted {
                "AND id = ?1"
            } else {
                "AND id = ?1"
            }
        } else {
            ""
        }
    );
    let mut rows = if let Some(id) = filter_id {
        let sql = if with_deleted {
            format!(
                "SELECT {} FROM user WHERE id = ?1 ORDER BY createdAt DESC",
                crate::auth::USER_COLUMNS
            )
        } else {
            format!(
                "SELECT {} FROM user WHERE id = ?1 AND deletedAt IS NULL ORDER BY createdAt DESC",
                crate::auth::USER_COLUMNS
            )
        };
        conn.query(sql, vec![turso::Value::Text(id)]).await?
    } else if with_deleted {
        conn.query(
            format!(
                "SELECT {} FROM user ORDER BY createdAt DESC",
                crate::auth::USER_COLUMNS
            ),
            (),
        )
        .await?
    } else {
        let _ = sql;
        conn.query(
            format!(
                "SELECT {} FROM user WHERE deletedAt IS NULL ORDER BY createdAt DESC",
                crate::auth::USER_COLUMNS
            ),
            (),
        )
        .await?
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(auth::UserRow::from_row(&row)?.to_admin_response());
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_user_admin(
    State(state): State<AppState>,
    auth: CurrentAuth,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.read")?;
    let user = auth::get_user_by_id(&state, &id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    Ok(Json(user.to_admin_response()))
}

pub async fn update_user_admin(
    State(state): State<AppState>,
    auth: CurrentAuth,
    axum::extract::Path(id): axum::extract::Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.update")?;
    let existing = auth::get_user_by_id(&state, &id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    let mut email = existing.email.clone();
    let mut name = existing.name.clone();
    let mut avatar_color = existing.avatar_color.clone();
    let mut storage_label = existing.storage_label.clone();
    let mut password = existing.password.clone();
    let mut pin_code = existing.pin_code.clone();
    let mut is_admin = existing.is_admin;
    let mut should_change_password = existing.should_change_password;
    let mut quota_size = existing.quota_size_in_bytes;
    if let Some(value) = body.get("isAdmin").and_then(Value::as_bool) {
        if auth.user.id == id && value != existing.is_admin {
            return Err(ApiError::BadRequest(
                "Admin status can only be changed by another admin".to_string(),
            ));
        }
    }
    if let Some(value) = body.get("email").and_then(Value::as_str) {
        validate_email(value)?;
        email = value.to_ascii_lowercase();
        if let Some(duplicate) = get_user_by_email(&state, &email).await? {
            if duplicate.id != id {
                return Err(ApiError::BadRequest("Email is not available".to_string()));
            }
        }
    }
    if let Some(value) = body.get("name") {
        name = value.as_str().unwrap_or("").to_string();
    }
    if let Some(value) = body.get("avatarColor") {
        avatar_color = value.as_str().map(ToString::to_string);
    }
    if let Some(value) = body.get("storageLabel") {
        let new_label = value
            .as_str()
            .filter(|value| !value.is_empty())
            .map(ToString::to_string);
        if new_label.is_some() && new_label != existing.storage_label {
            if let Some(label) = &new_label {
                let conn = state.db.connect().await?;
                let mut rows = conn
                    .query(
                        "SELECT id FROM user WHERE storageLabel = ?1 AND id != ?2",
                        vec![
                            turso::Value::Text(label.clone()),
                            turso::Value::Text(id.clone()),
                        ],
                    )
                    .await?;
                if rows.next().await?.is_some() {
                    return Err(ApiError::BadRequest(
                        "Storage label already in use by another account".to_string(),
                    ));
                }
            }
        }
        storage_label = new_label;
    }
    if let Some(value) = body.get("password").and_then(Value::as_str) {
        if !value.is_empty() {
            password = Some(hash_password(value)?);
        }
    }
    if let Some(value) = body.get("pinCode") {
        pin_code = match value.as_str() {
            Some(pin) if !pin.is_empty() => Some(hash_password(pin)?),
            _ => None,
        };
    }
    if let Some(value) = body.get("isAdmin").and_then(Value::as_bool) {
        is_admin = value;
    }
    if let Some(value) = body.get("shouldChangePassword").and_then(Value::as_bool) {
        should_change_password = value;
    }
    if let Some(value) = body.get("quotaSizeInBytes") {
        quota_size = value.as_i64();
    }
    let now = auth::now_iso();
    let update_id = uuid::Uuid::new_v4().to_string();
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE user SET email=?1, name=?2, avatarColor=?3, storageLabel=?4, password=?5, pinCode=?6, isAdmin=?7, shouldChangePassword=?8, quotaSizeInBytes=?9, updatedAt=?10, updateId=?11 WHERE id=?12",
        vec![
            turso::Value::Text(email),
            turso::Value::Text(name),
            avatar_color.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            storage_label.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            password.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            pin_code.map(turso::Value::Text).unwrap_or(turso::Value::Null),
            turso::Value::Integer(i64::from(is_admin)),
            turso::Value::Integer(i64::from(should_change_password)),
            quota_size.map(turso::Value::Integer).unwrap_or(turso::Value::Null),
            turso::Value::Text(now),
            turso::Value::Text(update_id),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    let user = auth::get_user_by_id(&state, &id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    Ok(Json(user.to_admin_response()))
}

pub async fn delete_user_admin(
    State(state): State<AppState>,
    auth: CurrentAuth,
    axum::extract::Path(id): axum::extract::Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.delete")?;
    if auth.user.id == id {
        return Err(ApiError::Forbidden(
            "Cannot delete your own account".to_string(),
        ));
    }
    let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
    let _user = auth::get_user_by_id(&state, &id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    let now = auth::now_iso();
    let update_id = uuid::Uuid::new_v4().to_string();
    let conn = state.db.connect().await?;
    let status = if force { "removing" } else { "deleted" };
    conn.execute(
        "UPDATE album SET deletedAt=?1, updatedAt=?2, updateId=?3 WHERE id IN (SELECT albumId FROM album_user WHERE userId=?4 AND role='owner')",
        vec![
            turso::Value::Text(now.clone()),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    conn.execute(
        "UPDATE user SET status=?1, deletedAt=?2, updatedAt=?3, updateId=?4 WHERE id=?5",
        vec![
            turso::Value::Text(status.to_string()),
            turso::Value::Text(now),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(update_id),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    let user = auth::get_user_by_id(&state, &id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    if force {
        conn.execute(
            "DELETE FROM user WHERE id = ?1",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
        state
            .realtime
            .publish("on_user_delete", Value::String(id.clone()));
    }
    Ok(Json(user.to_admin_response()))
}

pub async fn restore_user_admin(
    State(state): State<AppState>,
    auth: CurrentAuth,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.delete")?;
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE album SET deletedAt=NULL, updatedAt=?1, updateId=?2 WHERE id IN (SELECT albumId FROM album_user WHERE userId=?3 AND role='owner') AND deletedAt IS NOT NULL",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    conn.execute(
        "UPDATE user SET status='active', deletedAt=NULL, updatedAt=?1, updateId=?2 WHERE id=?3",
        vec![
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(id.clone()),
        ],
    )
    .await?;
    let user = auth::get_user_by_id(&state, &id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    Ok(Json(user.to_admin_response()))
}
