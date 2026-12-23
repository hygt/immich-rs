use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

const MAINTENANCE_KEY: &str = "maintenance-mode";
const MASKED_ERROR: &str = "Something went wrong, see logs!";

#[derive(Clone, Debug)]
pub struct MaintenanceState {
    pub active: bool,
    pub action: String,
    pub secret: String,
    pub username: String,
    pub task: Option<String>,
    pub progress: Option<i64>,
    pub error: Option<String>,
}

impl Default for MaintenanceState {
    fn default() -> Self {
        Self {
            active: false,
            action: "end".to_string(),
            secret: String::new(),
            username: String::new(),
            task: None,
            progress: None,
            error: None,
        }
    }
}

pub async fn load(state: &AppState) -> ApiResult<MaintenanceState> {
    let value = auth::get_system_metadata(state, MAINTENANCE_KEY).await?;
    let Some(value) = value else {
        return Ok(MaintenanceState::default());
    };
    let active = value
        .get("isMaintenanceMode")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !active {
        return Ok(MaintenanceState::default());
    }
    Ok(MaintenanceState {
        active: true,
        action: value
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("start")
            .to_string(),
        secret: value
            .get("secret")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        username: value
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        task: value.get("task").and_then(Value::as_str).map(ToString::to_string),
        progress: value.get("progress").and_then(Value::as_i64),
        error: value.get("error").and_then(Value::as_str).map(ToString::to_string),
    })
}

pub async fn save(state: &AppState, status: &MaintenanceState) -> ApiResult<()> {
    let value = if status.active {
        let mut object = serde_json::Map::new();
        object.insert("isMaintenanceMode".to_string(), Value::Bool(true));
        object.insert("action".to_string(), Value::String(status.action.clone()));
        object.insert("secret".to_string(), Value::String(status.secret.clone()));
        object.insert("username".to_string(), Value::String(status.username.clone()));
        if let Some(task) = &status.task {
            object.insert("task".to_string(), Value::String(task.clone()));
        }
        if let Some(progress) = status.progress {
            object.insert("progress".to_string(), Value::from(progress));
        }
        if let Some(error) = &status.error {
            object.insert("error".to_string(), Value::String(error.clone()));
        }
        Value::Object(object)
    } else {
        json!({ "isMaintenanceMode": false })
    };
    auth::set_system_metadata(state, MAINTENANCE_KEY, &value).await
}

pub async fn is_active(state: &AppState) -> ApiResult<bool> {
    Ok(load(state).await?.active)
}

fn sign_token(secret: &str, username: &str) -> String {
    let header = json!({ "alg": "HS256", "typ": "JWT" });
    let payload = json!({
        "username": username,
        "iat": chrono::Utc::now().timestamp(),
    });
    let header_part = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let payload_part = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
    let signing_input = format!("{header_part}.{payload_part}");
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hasher.update(b".");
    hasher.update(signing_input.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(hasher.finalize());
    format!("{signing_input}.{signature}")
}

fn token_username(status: &MaintenanceState, token: &str) -> Option<String> {
    if !status.active || status.secret.is_empty() {
        return None;
    }
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let mut hasher = Sha256::new();
    hasher.update(status.secret.as_bytes());
    hasher.update(b".");
    hasher.update(signing_input.as_bytes());
    let expected = URL_SAFE_NO_PAD.encode(hasher.finalize());
    if expected != parts[2] {
        return None;
    }
    let payload = URL_SAFE_NO_PAD.decode(parts[1]).ok()?;
    let value: Value = serde_json::from_slice(&payload).ok()?;
    value
        .get("username")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

pub async fn validate_token(state: &AppState, token: &str) -> ApiResult<Option<String>> {
    let status = load(state).await?;
    Ok(token_username(&status, token))
}

pub async fn authenticated_username(
    state: &AppState,
    headers: &HeaderMap,
) -> ApiResult<Option<String>> {
    let token = auth::cookie_value(headers, "immich_maintenance_token")
        .or_else(|| auth::header_string(headers, "x-immich-maintenance-token"));
    match token {
        Some(token) => validate_token(state, &token).await,
        None => Ok(None),
    }
}

pub fn public_status(mut status: Value) -> Value {
    if let Some(object) = status.as_object_mut() {
        if object.get("error").is_some() {
            object.insert("error".to_string(), Value::String(MASKED_ERROR.to_string()));
        }
    }
    status
}

pub fn status_value(status: &MaintenanceState, full: bool) -> Value {
    let action = if status.active {
        status.action.as_str()
    } else {
        "end"
    };
    let mut object = serde_json::Map::new();
    object.insert("active".to_string(), Value::Bool(status.active));
    object.insert("action".to_string(), Value::String(action.to_string()));
    if status.active {
        if let Some(task) = &status.task {
            object.insert("task".to_string(), Value::String(task.clone()));
        }
        if let Some(progress) = status.progress {
            object.insert("progress".to_string(), Value::from(progress));
        }
        if let Some(error) = &status.error {
            let message = if full { error.clone() } else { MASKED_ERROR.to_string() };
            object.insert("error".to_string(), Value::String(message));
        }
    }
    Value::Object(object)
}

pub async fn current_status(state: &AppState, full: bool) -> ApiResult<Value> {
    let status = load(state).await?;
    Ok(status_value(&status, full))
}

pub async fn broadcast_status(state: &AppState, status: &MaintenanceState) {
    state
        .realtime
        .publish("MaintenanceStatusV1", status_value(status, true));
}

pub async fn start_action(
    state: &AppState,
    action: &str,
    username: &str,
) -> ApiResult<String> {
    let status = MaintenanceState {
        active: true,
        action: action.to_string(),
        secret: auth::random_token(),
        username: username.to_string(),
        task: None,
        progress: None,
        error: None,
    };
    save(state, &status).await?;
    broadcast_status(state, &status).await;
    state
        .realtime
        .publish("AppRestartV1", json!({ "isMaintenanceMode": true }));
    state.realtime.restart_clients();
    Ok(sign_token(&status.secret, &status.username))
}

pub async fn update_action(
    state: &AppState,
    action: &str,
    task: Option<&str>,
    progress: Option<i64>,
    error: Option<String>,
) -> ApiResult<()> {
    let mut status = load(state).await?;
    if !status.active {
        status.active = true;
        status.secret = auth::random_token();
    }
    status.action = action.to_string();
    status.task = task.map(ToString::to_string);
    status.progress = progress;
    status.error = error;
    save(state, &status).await?;
    broadcast_status(state, &status).await;
    Ok(())
}

pub async fn end(state: &AppState) -> ApiResult<()> {
    let status = MaintenanceState::default();
    auth::delete_system_metadata(state, MAINTENANCE_KEY).await?;
    broadcast_status(state, &status).await;
    state
        .realtime
        .publish("AppRestartV1", json!({ "isMaintenanceMode": false }));
    state.realtime.restart_clients();
    Ok(())
}

pub fn require_not_active_for_setup(active: bool) -> ApiResult<()> {
    let _ = active;
    Ok(())
}

pub fn unauthorized(message: &str) -> ApiError {
    ApiError::Unauthorized(message.to_string())
}
