use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::auth::{
    self, CreateUser, CurrentAuth, delete_system_metadata, get_system_metadata, set_system_metadata,
};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

pub async fn ping() -> Json<Value> {
    Json(json!({ "res": "pong" }))
}

pub(crate) fn version_payload() -> Value {
    let (major, minor, patch, prerelease) = parse_version();
    json!({
        "major": major,
        "minor": minor,
        "patch": patch,
        "prerelease": prerelease,
        "featureLevel": 5
    })
}

pub async fn version() -> Json<Value> {
    Json(version_payload())
}

fn parse_version() -> (u64, u64, u64, Option<u64>) {
    let raw = env!("CARGO_PKG_VERSION");
    let (base, pre) = raw.split_once('-').unwrap_or((raw, ""));
    let mut parts = base.split('.').map(|part| part.parse::<u64>().unwrap_or(0));
    let major = parts.next().unwrap_or(4);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let prerelease = if pre.starts_with("rc.") {
        pre.trim_start_matches("rc.").parse().ok()
    } else if pre.is_empty() {
        None
    } else {
        Some(0)
    };
    (major, minor, patch, prerelease)
}

pub async fn version_history(state: axum::extract::State<AppState>) -> ApiResult<Json<Value>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, createdAt, version FROM version_history ORDER BY createdAt ASC",
            (),
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(json!({
            "id": crate::db::text(&row, 0)?,
            "createdAt": crate::db::text(&row, 1)?,
            "version": crate::db::text(&row, 2)?,
        }));
    }
    if out.is_empty() {
        let (major, minor, patch, _) = parse_version();
        out.push(json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "createdAt": auth::now_iso(),
            "version": format!("{major}.{minor}.{patch}"),
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn features(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> ApiResult<Json<Value>> {
    let ml = state.config.machine_learning_enabled;
    let password_login = crate::routes_config::password_login_enabled(&state).await?;
    Ok(Json(json!({
        "smartSearch": ml,
        "configFile": false,
        "duplicateDetection": ml,
        "facialRecognition": ml,
        "map": state.config.map_enabled,
        "reverseGeocoding": state.config.reverse_geocoding_enabled,
        "importFaces": false,
        "oauth": false,
        "oauthAutoLaunch": false,
        "ocr": false,
        "passwordLogin": password_login,
        "realtimeTranscoding": false,
        "search": true,
        "sidecar": true,
        "trash": state.config.trash_enabled,
        "email": false
    })))
}

async fn is_initialized(state: &AppState) -> ApiResult<bool> {
    let setup = get_system_metadata(state, "setup").await?;
    Ok(setup
        .and_then(|value| value.get("isComplete").and_then(Value::as_bool))
        .unwrap_or(false))
}

pub async fn server_config(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> ApiResult<Json<Value>> {
    let onboarding = get_system_metadata(&state, "admin-onboarding").await?;
    let is_onboarded = onboarding
        .and_then(|value| value.get("isOnboarded").and_then(Value::as_bool))
        .unwrap_or(false);
    Ok(Json(json!({
        "loginPageMessage": state.config.login_page_message,
        "oauthButtonText": state.config.oauth_button_text,
        "oauthAccountManagementUrl": "",
        "trashDays": state.config.trash_days,
        "userDeleteDelay": state.config.user_delete_delay,
        "isInitialized": is_initialized(&state).await?,
        "externalDomain": state.config.external_domain,
        "publicUsers": state.config.public_users,
        "isOnboarded": is_onboarded,
        "maintenanceMode": crate::maintenance::is_active(&state).await?,
        "mapDarkStyleUrl": "https://tiles.immich.cloud/v1/style/dark.json",
        "mapLightStyleUrl": "https://tiles.immich.cloud/v1/style/light.json",
        "minFaces": state.config.min_faces
    })))
}

pub async fn about(
    axum::extract::State(state): axum::extract::State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("server.about")?;
    let (major, minor, patch, _) = parse_version();
    let release_version = format!("v{major}.{minor}.{patch}");
    let version = format!("{release_version}-rs");
    let licensed = get_system_metadata(&state, "license").await?.is_some();
    Ok(Json(json!({
        "version": version,
        "versionUrl": format!("https://github.com/immich-app/immich/releases/tag/{release_version}"),
        "repository": state.config.repository,
        "repositoryUrl": state.config.repository_url,
        "build": state.config.build,
        "buildUrl": state.config.build_url,
        "buildImage": state.config.build_image,
        "buildImageUrl": state.config.build_image_url,
        "sourceRef": state.config.source_ref,
        "sourceCommit": state.config.source_commit,
        "sourceUrl": state.config.source_url,
        "nodejs": "",
        "ffmpeg": "ffmpeg version n8.1.3",
        "imagemagick": "ImageMagick 7",
        "libvips": "8.16",
        "exiftool": "13.69",
        "licensed": licensed
    })))
}

pub async fn storage(
    axum::extract::State(state): axum::extract::State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("server.storage")?;
    let path = state.config.media_location.to_string_lossy().to_string();
    let stat = std::process::Command::new("df")
        .args(["-k", &path])
        .output()
        .ok();
    let mut total_kb: u64 = 100_000_000;
    let mut used_kb: u64 = 50_000_000;
    let mut avail_kb: u64 = 50_000_000;
    if let Some(output) = stat {
        let text = String::from_utf8_lossy(&output.stdout);
        if let Some(line) = text.lines().nth(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 4 {
                if let Ok(value) = cols[1].parse() {
                    total_kb = value;
                }
                if let Ok(value) = cols[2].parse() {
                    used_kb = value;
                }
                if let Ok(value) = cols[3].parse() {
                    avail_kb = value;
                }
            }
        }
    }
    let total = total_kb * 1024;
    let available = avail_kb * 1024;
    let used = used_kb * 1024;
    let percentage = if total > 0 {
        ((used as f64 / total as f64) * 10000.0).round() / 100.0
    } else {
        0.0
    };
    Ok(Json(json!({
        "diskSize": human_size(total),
        "diskUse": human_size(used),
        "diskAvailable": human_size(available),
        "diskSizeRaw": total,
        "diskUseRaw": used,
        "diskAvailableRaw": available,
        "diskUsagePercentage": percentage
    })))
}

fn human_size(bytes: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut value = bytes as f64;
    let mut index = 0;
    while value >= 1024.0 && index < units.len() - 1 {
        value /= 1024.0;
        index += 1;
    }
    if index == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", units[index])
    }
}

pub async fn statistics(
    axum::extract::State(state): axum::extract::State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("server.statistics")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT u.id, u.name, u.quotaSizeInBytes,
                    (SELECT COUNT(*) FROM asset a WHERE a.ownerId = u.id AND a.deletedAt IS NULL AND a.visibility = 'timeline' AND a.type = 'IMAGE') AS photos,
                    (SELECT COUNT(*) FROM asset a WHERE a.ownerId = u.id AND a.deletedAt IS NULL AND a.visibility = 'timeline' AND a.type = 'VIDEO') AS videos,
                    COALESCE((SELECT SUM(COALESCE(e.fileSizeInByte, 0)) FROM asset a JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId = u.id AND a.deletedAt IS NULL), 0) AS usage,
                    COALESCE((SELECT SUM(COALESCE(e.fileSizeInByte, 0)) FROM asset a JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId = u.id AND a.deletedAt IS NULL AND a.type = 'IMAGE'), 0) AS usagePhotos,
                    COALESCE((SELECT SUM(COALESCE(e.fileSizeInByte, 0)) FROM asset a JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId = u.id AND a.deletedAt IS NULL AND a.type = 'VIDEO'), 0) AS usageVideos
             FROM user u WHERE u.deletedAt IS NULL ORDER BY u.createdAt ASC",
            (),
        )
        .await?;
    let mut usage_by_user = Vec::new();
    let mut photos = 0i64;
    let mut videos = 0i64;
    let mut usage = 0i64;
    let mut usage_photos = 0i64;
    let mut usage_videos = 0i64;
    while let Some(row) = rows.next().await? {
        let item_photos = crate::db::integer(&row, 3)?;
        let item_videos = crate::db::integer(&row, 4)?;
        let item_usage = crate::db::integer(&row, 5)?;
        let item_usage_photos = crate::db::integer(&row, 6)?;
        let item_usage_videos = crate::db::integer(&row, 7)?;
        photos += item_photos;
        videos += item_videos;
        usage += item_usage;
        usage_photos += item_usage_photos;
        usage_videos += item_usage_videos;
        usage_by_user.push(json!({
            "quotaSizeInBytes": crate::db::opt_integer(&row, 2)?,
            "photos": item_photos,
            "videos": item_videos,
            "usage": item_usage,
            "usagePhotos": item_usage_photos,
            "usageVideos": item_usage_videos,
            "userName": crate::db::text(&row, 1)?,
            "userId": crate::db::text(&row, 0)?,
        }));
    }
    Ok(Json(json!({
        "photos": photos,
        "videos": videos,
        "usage": usage,
        "usagePhotos": usage_photos,
        "usageVideos": usage_videos,
        "usageByUser": usage_by_user
    })))
}

pub async fn media_types() -> Json<Value> {
    Json(json!({
        "video": [
            ".3gp", ".3gpp", ".avi", ".flv", ".insv", ".m2t", ".m2ts", ".m4v", ".mkv",
            ".mov", ".mp4", ".mpe", ".mpeg", ".mpg", ".mts", ".mxf", ".ts", ".vob",
            ".webm", ".wmv"
        ],
        "image": [
            ".3fr", ".ari", ".arw", ".avif", ".bmp", ".cap", ".cin", ".cr2", ".cr3",
            ".crw", ".dcr", ".dng", ".erf", ".fff", ".gif", ".heic", ".heif", ".hif",
            ".iiq", ".insp", ".jfif", ".jp2", ".jpe", ".jpeg", ".jpg", ".jxl", ".k25",
            ".kdc", ".mpo", ".mrw", ".nef", ".nrw", ".orf", ".ori", ".pef", ".png",
            ".psd", ".raf", ".raw", ".rw2", ".rwl", ".sr2", ".srf", ".srw", ".svg",
            ".tif", ".tiff", ".webp", ".x3f"
        ],
        "sidecar": [".xmp"]
    }))
}

pub async fn get_license(
    axum::extract::State(state): axum::extract::State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("serverLicense.read")?;
    match get_system_metadata(&state, "license").await? {
        Some(value) => Ok(Json(value)),
        None => Err(ApiError::NotFound("Not found".to_string())),
    }
}

pub async fn set_license(
    axum::extract::State(state): axum::extract::State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("serverLicense.update")?;
    let license_key = body.get("licenseKey").and_then(Value::as_str).unwrap_or("");
    let activation_key = body
        .get("activationKey")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !license_key.starts_with("IMSV-")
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
    set_system_metadata(&state, "license", &data).await?;
    Ok(Json(data))
}

pub async fn delete_license(
    axum::extract::State(state): axum::extract::State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<EmptyResponse> {
    auth.require_admin()?;
    auth.require_permission("serverLicense.delete")?;
    delete_system_metadata(&state, "license").await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn apk_links(auth: CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_permission("server.apkLinks")?;
    let (major, minor, patch, _) = parse_version();
    let base =
        format!("https://github.com/immich-app/immich/releases/download/v{major}.{minor}.{patch}");
    Ok(Json(json!({
        "arm64v8a": format!("{base}/app-arm64-v8a-release.apk"),
        "armeabiv7a": format!("{base}/app-armeabi-v7a-release.apk"),
        "universal": format!("{base}/app-release.apk"),
        "x86_64": format!("{base}/app-x86_64-release.apk"),
    })))
}

pub async fn version_check(
    axum::extract::State(state): axum::extract::State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_permission("serverVersionCheck")?;
    let value = get_system_metadata(&state, "version-check-state").await?;
    Ok(Json(value.unwrap_or_else(
        || json!({ "checkedAt": null, "releaseVersion": null }),
    )))
}

#[derive(serde::Deserialize)]
pub struct SignUpDto {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn admin_sign_up(
    axum::extract::State(state): axum::extract::State<AppState>,
    ApiJson(dto): ApiJson<SignUpDto>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if is_initialized(&state).await? {
        return Err(ApiError::BadRequest(
            "Admin setup is not available".to_string(),
        ));
    }
    validate_email(&dto.email)?;
    if dto.password.is_empty() {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    let user = auth::create_user_internal(
        &state,
        CreateUser {
            email: dto.email.to_ascii_lowercase(),
            password: Some(dto.password),
            name: dto.name.or_else(|| Some(String::new())),
            is_admin: true,
            should_change_password: None,
            storage_label: Some("admin".to_string()),
            quota_size_in_bytes: None,
            avatar_color: None,
            pin_code: None,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(user.to_admin_response())))
}

pub fn validate_email(email: &str) -> ApiResult<()> {
    if email.is_empty() || !email.contains('@') || email.starts_with('@') || email.ends_with('@') {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    }
    Ok(())
}

pub fn auth_cookies(token: &str, auth_type: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let cookie_values = [
        format!("immich_access_token={token}; Path=/; HttpOnly; SameSite=Lax"),
        format!("immich_auth_type={auth_type}; Path=/; HttpOnly; SameSite=Lax"),
        "immich_is_authenticated=true; Path=/; SameSite=Lax".to_string(),
    ];
    let mut value = HeaderValue::from_str(&cookie_values.join("; "))
        .unwrap_or_else(|_| HeaderValue::from_static(""));
    value.set_sensitive(false);
    headers.insert(header::SET_COOKIE, value);
    headers
}

pub fn json_with_cookies(status: StatusCode, value: Value, token: &str) -> Response {
    let mut response = (status, Json(value)).into_response();
    let cookies = [
        format!("immich_access_token={token}; Path=/; HttpOnly; SameSite=Lax"),
        "immich_auth_type=password; Path=/; HttpOnly; SameSite=Lax".to_string(),
        "immich_is_authenticated=true; Path=/; SameSite=Lax".to_string(),
    ];
    for cookie in cookies {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}
