use std::path::{Component, Path, PathBuf};

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

use crate::state::AppState;

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") | Some("map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn safe_join(root: &Path, request_path: &str) -> Option<PathBuf> {
    let relative = request_path.trim_start_matches('/');
    if relative.is_empty() {
        return Some(root.join("index.html"));
    }
    let candidate = Path::new(relative);
    if candidate
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(root.join(candidate))
}

fn embedded_asset(relative: &str) -> Option<&'static [u8]> {
    let assets = crate::embedded_assets::EMBEDDED_WEB_ASSETS;
    assets
        .binary_search_by_key(&relative, |(name, _)| *name)
        .ok()
        .map(|index| assets[index].1)
}

fn bytes_response(bytes: Vec<u8>, content_type: &str) -> Response {
    let mut response = bytes.into_response();
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
}

pub async fn spa_fallback(State(state): State<AppState>, uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") || path == "/api" {
        return crate::error::ApiError::NotFound("Not found".to_string()).into_response();
    }
    let relative = path.trim_start_matches('/');
    let root = state
        .config
        .web_root
        .clone()
        .unwrap_or_else(|| PathBuf::from("../web/build"));
    if let Some(file_path) = safe_join(&root, path) {
        if let Ok(bytes) = tokio::fs::read(&file_path).await {
            return bytes_response(bytes, mime_for(&file_path));
        }
    }
    let asset_name = if relative.is_empty() {
        "index.html"
    } else {
        relative
    };
    if let Some(bytes) = embedded_asset(asset_name) {
        return bytes_response(bytes.to_vec(), mime_for(Path::new(asset_name)));
    }
    let index = root.join("index.html");
    if let Ok(bytes) = tokio::fs::read(&index).await {
        return bytes_response(bytes, "text/html; charset=utf-8");
    }
    if let Some(bytes) = embedded_asset("index.html") {
        return bytes_response(bytes.to_vec(), "text/html; charset=utf-8");
    }
    let html = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Immich</title></head><body><div id=\"app\"></div></body></html>";
    let mut response = (StatusCode::OK, html.to_string()).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}
