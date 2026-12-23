use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};

use crate::auth::{CurrentAuth, get_system_metadata, set_system_metadata};
use crate::error::{ApiError, ApiResult};
use crate::extract::ApiJson;
use crate::state::AppState;

const DEFAULT_CONFIG: &str = include_str!("default-config.json");

pub fn default_config() -> Value {
    serde_json::from_str(DEFAULT_CONFIG).unwrap_or_else(|_| json!({}))
}

pub(crate) async fn current_config(state: &AppState) -> ApiResult<Value> {
    let mut config = default_config();
    if let Some(stored) = get_system_metadata(state, "system-config").await? {
        crate::preferences::merge_values(&mut config, &stored);
    }
    Ok(config)
}

pub async fn password_login_enabled(state: &AppState) -> ApiResult<bool> {
    if let Some(stored) = get_system_metadata(state, "system-config").await? {
        if let Some(enabled) = stored
            .pointer("/passwordLogin/enabled")
            .and_then(Value::as_bool)
        {
            return Ok(enabled);
        }
    }
    Ok(state.config.password_login_enabled)
}

pub async fn get_system_config(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("systemConfig.read")?;
    Ok(Json(current_config(&state).await?))
}

pub async fn get_system_config_defaults(
    State(_state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("systemConfig.read")?;
    Ok(Json(default_config()))
}

pub(crate) fn validate_template(template: &str) -> bool {
    let allowed = [
        "y", "iy", "yy", "MM", "M", "MMM", "MMMM", "dd", "d", "H", "HH", "h", "hh", "mm", "m",
        "ss", "s", "SSS", "ww", "w", "W", "WW", "filename", "ext", "extUpper", "checksum", "album",
        "album-startDate-y", "city", "state", "country", "year", "month", "day", "hour", "minute",
        "second", "make", "model", "lensModel", "assetId", "#if album", "/if", "else",
    ];
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return false;
        };
        let token = after[..end].trim();
        if !allowed.contains(&token) {
            return false;
        }
        rest = &after[end + 2..];
    }
    true
}

pub async fn update_system_config(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("systemConfig.update")?;
    if let Some(template) = body
        .get("storageTemplate")
        .and_then(|value| value.get("template"))
        .and_then(Value::as_str)
    {
        if !validate_template(template) {
            return Err(ApiError::BadRequest(format!(
                "Invalid storage template: {template}"
            )));
        }
    }
    let mut issues = Vec::new();
    if let Some(oauth) = body.get("oauth") {
        if let Some(timeout) = oauth.get("timeout").and_then(Value::as_i64) {
            if timeout < 1 {
                issues.push(json!({
                    "path": ["oauth", "timeout"],
                    "message": "Too small",
                    "code": "too_small",
                    "minimum": 1,
                    "inclusive": true
                }));
            }
        }
        if let Some(issuer) = oauth.get("issuerUrl").and_then(Value::as_str) {
            if !issuer.is_empty()
                && !issuer.starts_with("http://")
                && !issuer.starts_with("https://")
            {
                issues.push(json!({
                    "path": ["oauth", "issuerUrl"],
                    "message": "Invalid URL",
                    "code": "custom"
                }));
            }
        }
    }
    if !issues.is_empty() {
        return Err(ApiError::Validation(issues));
    }
    let mut merged = current_config(&state).await?;
    let old_clip_model = merged
        .pointer("/machineLearning/clip/modelName")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    crate::preferences::merge_values(&mut merged, &body);
    let new_clip_model = merged
        .pointer("/machineLearning/clip/modelName")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    if old_clip_model != new_clip_model {
        let conn = state.db.connect().await?;
        conn.execute("DELETE FROM smart_search", ()).await?;
    }
    set_system_metadata(&state, "system-config", &merged).await?;
    Ok(Json(merged))
}

pub async fn get_user_config(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("userConfig.read")?;
    let config = current_config(&state).await?;
    Ok(Json(config))
}

pub async fn get_user_config_defaults(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_permission("userConfig.read")?;
    Ok(Json(default_config()))
}

pub async fn get_public_config(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let config = current_config(&state).await?;
    let password_login = password_login_enabled(&state).await?;
    let map_enabled = state.config.map_enabled;
    Ok(Json(json!({
        "server": {
            "loginPageMessage": config.pointer("/server/loginPageMessage").cloned().unwrap_or(json!("")),
        },
        "passwordLogin": {
            "enabled": password_login,
        },
        "oauth": {
            "enabled": false,
            "autoLaunch": false,
            "buttonText": config.pointer("/oauth/buttonText").cloned().unwrap_or(json!("Login with OAuth")),
        },
        "passkey": {
            "enabled": false,
        },
        "map": {
            "enabled": map_enabled,
            "darkStyle": config.pointer("/map/darkStyle").cloned().unwrap_or(json!("https://tiles.immich.cloud/v1/style/dark.json")),
            "lightStyle": config.pointer("/map/lightStyle").cloned().unwrap_or(json!("https://tiles.immich.cloud/v1/style/light.json")),
        },
        "ffmpeg": {
            "realtime": {
                "enabled": false,
            },
        },
    })))
}

pub async fn get_public_config_defaults() -> Json<Value> {
    Json(json!({
        "server": { "loginPageMessage": "" },
        "passwordLogin": { "enabled": true },
        "oauth": { "enabled": false, "autoLaunch": false, "buttonText": "Login with OAuth" },
        "passkey": { "enabled": false },
        "map": {
            "enabled": true,
            "darkStyle": "https://tiles.immich.cloud/v1/style/dark.json",
            "lightStyle": "https://tiles.immich.cloud/v1/style/light.json",
        },
        "ffmpeg": { "realtime": { "enabled": false } },
    }))
}

pub(crate) const STORAGE_PRESETS: &[&str] = &[
    "{{y}}/{{y}}-{{MM}}-{{dd}}/{{filename}}",
    "{{y}}/{{MM}}-{{dd}}/{{filename}}",
    "{{y}}/{{MMMM}}-{{dd}}/{{filename}}",
    "{{y}}/{{MM}}/{{filename}}",
    "{{y}}/{{#if album}}{{album}}{{else}}Other/{{MM}}{{/if}}/{{filename}}",
    "{{#if album}}{{album-startDate-y}}/{{album}}{{else}}{{y}}/Other/{{MM}}{{/if}}/{{filename}}",
    "{{y}}/{{MMM}}/{{filename}}",
    "{{y}}/{{MMMM}}/{{filename}}",
    "{{y}}/{{MM}}/{{dd}}/{{filename}}",
    "{{y}}/{{MMMM}}/{{dd}}/{{filename}}",
    "{{y}}/{{y}}-{{MM}}/{{y}}-{{MM}}-{{dd}}/{{filename}}",
    "{{y}}-{{MM}}-{{dd}}/{{filename}}",
    "{{y}}-{{MMM}}-{{dd}}/{{filename}}",
    "{{y}}-{{MMMM}}-{{dd}}/{{filename}}",
    "{{y}}/{{y}}-{{MM}}/{{filename}}",
    "{{y}}/{{y}}-{{WW}}/{{filename}}",
    "{{y}}/{{y}}-{{MM}}-{{dd}}/{{assetId}}",
    "{{y}}/{{y}}-{{MM}}/{{assetId}}",
    "{{y}}/{{y}}-{{WW}}/{{assetId}}",
    "{{album}}/{{filename}}",
    "{{make}}/{{model}}/{{lensModel}}/{{filename}}",
];

fn storage_option_values() -> Value {
    json!({
        "dayOptions": ["d", "dd"],
        "hourOptions": ["h", "hh", "H", "HH"],
        "minuteOptions": ["m", "mm"],
        "monthOptions": ["M", "MM", "MMM", "MMMM"],
        "secondOptions": ["s", "ss", "SSS"],
        "weekOptions": ["W", "WW"],
        "yearOptions": ["y", "yy"],
    })
}

pub(crate) fn render_storage_preview(template: &str) -> String {
    let values: HashMap<&str, &str> = HashMap::from([
        ("y", "2022"), ("iy", "2022"), ("yy", "22"),
        ("MM", "02"), ("M", "2"), ("MMM", "Feb"), ("MMMM", "February"),
        ("dd", "03"), ("d", "3"), ("ww", "05"), ("w", "5"), ("W", "05"), ("WW", "05"),
        ("HH", "04"), ("H", "4"), ("hh", "04"), ("h", "4"),
        ("mm", "56"), ("m", "56"), ("ss", "05"), ("s", "5"), ("SSS", "250"),
        ("filename", "IMAGE_56437"), ("ext", "jpg"), ("extUpper", "JPG"),
        ("checksum", "abc123"), ("album", "Album Name"), ("album-startDate-y", "2021"),
        ("city", "Paris"), ("state", "Ile-de-France"), ("country", "France"),
        ("make", "FUJIFILM"), ("model", "X-T50"), ("lensModel", "XF27mm F2.8 R WR"),
        ("assetId", "a8312960-e277-447d-b4ea-56717ccba856"),
        ("year", "2022"), ("month", "02"), ("day", "03"), ("hour", "04"), ("minute", "56"),
        ("second", "05"),
    ]);
    render_template_segment(template, &values)
}

fn render_template_segment(template: &str, values: &HashMap<&str, &str>) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let token = after[..end].trim();
            if let Some(condition) = token.strip_prefix("#if ") {
                let block_rest = &after[end + 2..];
                if let Some(close) = block_rest.find("{{/if}}") {
                    let inner = &block_rest[..close];
                    let (truthy, falsy) = inner
                        .split_once("{{else}}")
                        .unwrap_or((inner, ""));
                    let condition_value = values.get(condition.trim()).copied().unwrap_or("");
                    let chosen = if condition_value.is_empty() { falsy } else { truthy };
                    out.push_str(&render_template_segment(chosen, values));
                    rest = &block_rest[close + "{{/if}}".len()..];
                    continue;
                }
            } else if let Some(value) = values.get(token) {
                out.push_str(value);
                rest = &after[end + 2..];
                continue;
            }
            rest = &after[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

pub async fn storage_template_options(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    let mut response = storage_option_values();
    response["presetOptions"] = json!(STORAGE_PRESETS);
    Ok(Json(response))
}
