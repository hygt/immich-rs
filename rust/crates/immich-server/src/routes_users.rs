use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::auth::{
    self, CurrentAuth, get_user_by_email, get_user_by_id, get_user_metadata, upsert_user_metadata,
};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::preferences::preferences_with_patch;
use crate::routes_server::validate_email;
use crate::state::AppState;

pub async fn list_users(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("user.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            format!(
                "SELECT {} FROM user WHERE deletedAt IS NULL ORDER BY createdAt ASC",
                auth::USER_COLUMNS
            ),
            (),
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(auth::UserRow::from_row(&row)?.to_user_response());
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_me(State(state): State<AppState>, auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_permission("user.read")?;
    let user = get_user_by_id(&state, &auth.user.id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    Ok(Json(user.to_admin_response()))
}

pub async fn update_me(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("user.update")?;
    let existing = get_user_by_id(&state, &auth.user.id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    let mut email = existing.email.clone();
    if let Some(value) = body.get("email").and_then(Value::as_str) {
        validate_email(value)?;
        email = value.to_ascii_lowercase();
        if let Some(duplicate) = get_user_by_email(&state, &email).await? {
            if duplicate.id != existing.id {
                return Err(ApiError::BadRequest("Email is not available".to_string()));
            }
        }
    }
    let name = body
        .get("name")
        .map(|value| value.as_str().unwrap_or("").to_string())
        .unwrap_or_else(|| existing.name.clone());
    let avatar_color = match body.get("avatarColor") {
        Some(value) => value.as_str().map(ToString::to_string),
        None => existing.avatar_color.clone(),
    };
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE user SET email=?1, name=?2, avatarColor=?3, updatedAt=?4, updateId=?5 WHERE id=?6",
        vec![
            turso::Value::Text(email),
            turso::Value::Text(name),
            avatar_color
                .map(turso::Value::Text)
                .unwrap_or(turso::Value::Null),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(existing.id.clone()),
        ],
    )
    .await?;
    let user = get_user_by_id(&state, &existing.id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    Ok(Json(user.to_admin_response()))
}

pub async fn get_my_preferences(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("userPreference.read")?;
    get_preferences_response(&state, &auth.user.id).await
}

pub async fn update_my_preferences(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("userPreference.update")?;
    update_preferences_for(&state, &auth.user.id, body).await
}

pub async fn update_preferences_for(
    state: &AppState,
    user_id: &str,
    body: Value,
) -> ApiResult<Json<Value>> {
    let existing = get_user_metadata(state, user_id, "preferences").await?;
    let mut merged = preferences_with_patch(existing);
    crate::preferences::merge_values(&mut merged, &body);
    upsert_user_metadata(state, user_id, "preferences", &merged).await?;
    Ok(Json(merged))
}

pub async fn get_preferences_response(state: &AppState, user_id: &str) -> ApiResult<Json<Value>> {
    let existing = get_user_metadata(state, user_id, "preferences").await?;
    Ok(Json(preferences_with_patch(existing)))
}

pub async fn get_admin_user_preferences(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.read")?;
    let _ = get_user_by_id(&state, &id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    let Json(mut prefs) = get_preferences_response(&state, &id).await?;
    strip_apprise_urls(&mut prefs);
    Ok(Json(prefs))
}

fn strip_apprise_urls(prefs: &mut Value) {
    if let Some(notifications) = prefs
        .get_mut("appriseNotifications")
        .and_then(Value::as_object_mut)
    {
        notifications.insert("urls".to_string(), json!([]));
    }
}

fn apprise_urls(prefs: &Value) -> Value {
    prefs
        .get("appriseNotifications")
        .and_then(|value| value.get("urls"))
        .cloned()
        .unwrap_or_else(|| json!([]))
}

pub async fn update_admin_user_preferences(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("adminUser.update")?;
    let _ = get_user_by_id(&state, &id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    let existing = get_user_metadata(&state, &id, "preferences")
        .await?
        .map(|value| apprise_urls(&value))
        .unwrap_or_else(|| json!([]));
    let Json(mut updated) = update_preferences_for(&state, &id, body).await?;
    if let Some(notifications) = updated
        .get_mut("appriseNotifications")
        .and_then(Value::as_object_mut)
    {
        notifications.insert("urls".to_string(), existing);
    }
    strip_apprise_urls(&mut updated);
    Ok(Json(updated))
}

pub async fn get_my_onboarding(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    let is_onboarded = auth::is_onboarded(&state, &auth.user.id).await?;
    Ok(Json(json!({ "isOnboarded": is_onboarded })))
}

pub async fn set_my_onboarding(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    let is_onboarded = body
        .get("isOnboarded")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    upsert_user_metadata(
        &state,
        &auth.user.id,
        "onboarding",
        &json!({ "isOnboarded": is_onboarded }),
    )
    .await?;
    Ok(Json(json!({ "isOnboarded": is_onboarded })))
}

pub async fn delete_my_onboarding(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<EmptyResponse> {
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM user_metadata WHERE userId = ?1 AND key = 'onboarding'",
        vec![turso::Value::Text(auth.user.id.clone())],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn get_user(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("user.read")?;
    let user = get_user_by_id(&state, &id, false)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".to_string()))?;
    Ok(Json(user.to_user_response()))
}

pub async fn get_my_license(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("userLicense.read")?;
    match get_user_metadata(&state, &auth.user.id, "license").await? {
        Some(value) => Ok(Json(value)),
        None => Err(ApiError::NotFound("Not found".to_string())),
    }
}

pub async fn set_my_license(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("userLicense.update")?;
    let license_key = body.get("licenseKey").and_then(Value::as_str).unwrap_or("");
    let activation_key = body
        .get("activationKey")
        .and_then(Value::as_str)
        .unwrap_or("");
    if (!license_key.starts_with("IMCL-") && !license_key.starts_with("IMSV-"))
        || activation_key.starts_with("invalid")
        || activation_key.len() < 20
    {
        return Err(ApiError::BadRequest("Invalid license key".to_string()));
    }
    let data = json!({
        "licenseKey": license_key,
        "activationKey": activation_key,
        "activatedAt": auth::now_iso(),
    });
    upsert_user_metadata(&state, &auth.user.id, "license", &data).await?;
    Ok(Json(data))
}

pub async fn delete_my_license(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("userLicense.delete")?;
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM user_metadata WHERE userId = ?1 AND key = 'license'",
        vec![turso::Value::Text(auth.user.id.clone())],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}
