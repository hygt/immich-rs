use std::sync::Arc;

use axum::Json;
use axum::extract::{Multipart, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::engine::{MlEngine, ModelInput, PipelineRequest};
use crate::image_ops::decode_image;

async fn root() -> Json<Value> {
    Json(json!({ "message": "Immich ML" }))
}

async fn ping() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "pong",
    )
        .into_response()
}

fn error_response(status: StatusCode, detail: impl Into<String>) -> Response {
    (status, Json(json!({ "detail": detail.into() }))).into_response()
}

fn map_error(error: anyhow::Error) -> Response {
    let message = error.to_string();
    if message.contains("Invalid request format") || message.contains("No model task requested") {
        return error_response(StatusCode::UNPROCESSABLE_ENTITY, message);
    }
    if message.contains("Image has zero width or height") || message.contains("depends on output") {
        return error_response(StatusCode::BAD_REQUEST, message);
    }
    tracing::warn!("ML prediction failed: {error:#}");
    error_response(StatusCode::INTERNAL_SERVER_ERROR, message)
}

async fn predict(State(engine): State<Arc<MlEngine>>, mut multipart: Multipart) -> Response {
    let mut entries_json: Option<String> = None;
    let mut image_bytes: Option<Vec<u8>> = None;
    let mut text: Option<String> = None;
    loop {
        match multipart.next_field().await {
            Ok(Some(field)) => {
                let name = field.name().unwrap_or("").to_string();
                match name.as_str() {
                    "entries" => {
                        if let Ok(value) = field.text().await {
                            entries_json = Some(value);
                        }
                    }
                    "text" => {
                        if let Ok(value) = field.text().await {
                            text = Some(value);
                        }
                    }
                    "image" => {
                        if let Ok(value) = field.bytes().await {
                            image_bytes = Some(value.to_vec());
                        }
                    }
                    _ => {
                        let _ = field.bytes().await;
                    }
                }
            }
            Ok(None) => break,
            Err(error) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    format!("Unable to parse multipart request: {error}"),
                );
            }
        }
    }
    let entries = match entries_json {
        Some(entries) => entries,
        None => String::new(),
    };
    let request: PipelineRequest = match serde_json::from_str(&entries) {
        Ok(request) => request,
        Err(error) => {
            tracing::debug!("invalid ML request format: {error}");
            return error_response(StatusCode::UNPROCESSABLE_ENTITY, "Invalid request format.");
        }
    };
    if !MlEngine::has_tasks(&request) {
        return error_response(StatusCode::UNPROCESSABLE_ENTITY, "No model task requested.");
    }
    let input = if let Some(bytes) = image_bytes {
        match decode_image(&bytes) {
            Ok(image) => {
                if image.width == 0 || image.height == 0 {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "Image has zero width or height",
                    );
                }
                ModelInput::Image(image)
            }
            Err(error) => return map_error(error),
        }
    } else if let Some(text) = text {
        ModelInput::Text(text)
    } else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Either image or text must be provided",
        );
    };
    let response = tokio::task::spawn_blocking(move || engine.predict(&request, input)).await;
    let response = match response {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return map_error(error),
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    Json(response).into_response()
}

async fn models(State(engine): State<Arc<MlEngine>>) -> Json<Value> {
    Json(engine.cache_stats())
}

pub fn router(engine: Arc<MlEngine>) -> axum::Router {
    axum::Router::new()
        .route("/", axum::routing::get(root))
        .route("/ping", axum::routing::get(ping))
        .route("/models", axum::routing::get(models))
        .route("/predict", axum::routing::post(predict))
        .with_state(engine)
}

pub fn preload_from_env(engine: &MlEngine) {
    for (key, kind) in [
        ("MACHINE_LEARNING_PRELOAD__CLIP__VISUAL", "visual"),
        ("MACHINE_LEARNING_PRELOAD__CLIP__TEXTUAL", "textual"),
        ("MACHINE_LEARNING_PRELOAD__FACIAL_RECOGNITION__DETECTION", "detection"),
        ("MACHINE_LEARNING_PRELOAD__FACIAL_RECOGNITION__RECOGNITION", "recognition"),
    ] {
        let Ok(value) = std::env::var(key) else {
            continue;
        };
        for name in value.split(',').map(str::trim).filter(|name| !name.is_empty()) {
            let result = match kind {
                "visual" => engine.visual(name).map(|_| ()),
                "textual" => engine.textual(name).map(|_| ()),
                "detection" => engine.detector(name).map(|_| ()),
                "recognition" => engine.recognizer(name).map(|_| ()),
                _ => Ok(()),
            };
            if let Err(error) = result {
                tracing::warn!("unable to preload model {name}: {error:#}");
            } else {
                tracing::info!("preloaded {kind} model {name}");
            }
        }
    }
}
