use axum::Json;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use serde_json::Value;

use crate::auth::{self, CurrentAuth};
use crate::error::{ApiError, ApiResult};
use crate::extract::EmptyResponse;
use crate::integrity;
use crate::state::AppState;

fn require_maintenance(auth: &CurrentAuth) -> ApiResult<()> {
    auth.require_admin()?;
    auth.require_permission("maintenance")?;
    Ok(())
}

fn validate_type(kind: &str) -> ApiResult<()> {
    if integrity::TYPES.contains(&kind) {
        Ok(())
    } else {
        Err(ApiError::BadRequest("Validation failed".to_string()))
    }
}

pub async fn get_integrity_summary(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    require_maintenance(&auth)?;
    Ok(Json(integrity::summary(&state).await?))
}

pub async fn get_integrity_report(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    require_maintenance(&auth)?;
    let query = raw.unwrap_or_default();
    let kind = auth::query_param(&query, "type")
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    validate_type(&kind)?;
    let cursor = auth::query_param(&query, "cursor");
    let limit = auth::query_param(&query, "limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(500);
    Ok(Json(
        integrity::report_list(&state, &kind, cursor.as_deref(), limit).await?,
    ))
}

pub async fn delete_integrity_report(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    require_maintenance(&auth)?;
    integrity::delete_report_by_id(&state, &id).await?;
    Ok(EmptyResponse(StatusCode::OK))
}

pub async fn get_integrity_report_csv(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(kind): Path<String>,
) -> ApiResult<Response> {
    require_maintenance(&auth)?;
    validate_type(&kind)?;
    let csv = integrity::report_csv(&state, &kind).await?;
    let filename = format!("{}-{}.csv", chrono::Utc::now().timestamp_millis(), kind);
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/csv")
        .header(header::CACHE_CONTROL, "private, no-cache, no-transform")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .body(Body::from(csv))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(response)
}

pub async fn get_integrity_report_file(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    require_maintenance(&auth)?;
    let report = integrity::report_file_path(&state, &id).await?;
    let bytes = tokio::fs::read(crate::media_path::resolve_path(&state, &report.path))
        .await
        .map_err(|_| ApiError::NotFound("Not found".to_string()))?;
    let filename = std::path::Path::new(&report.path)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "private, no-cache, no-transform")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .body(Body::from(bytes))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(response)
}
