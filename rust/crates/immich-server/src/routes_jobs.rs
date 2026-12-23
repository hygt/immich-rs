use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::auth::CurrentAuth;
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::jobs;
use crate::state::AppState;

fn validate_queue(name: &str) -> ApiResult<()> {
    if jobs::QUEUES.contains(&name) {
        Ok(())
    } else {
        Err(ApiError::BadRequest("Invalid queue name".to_string()))
    }
}

pub async fn queues_legacy(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    Ok(Json(jobs::all_queue_counts(&state).await?))
}

pub async fn queues_list(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    Ok(Json(jobs::queue_list(&state).await?))
}

pub async fn get_queue(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    validate_queue(&name)?;
    Ok(Json(jobs::queue_counts(&state, &name).await?))
}

pub async fn queue_command(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(name): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    validate_queue(&name)?;
    let command = body
        .get("command")
        .or_else(|| body.get("action"))
        .and_then(Value::as_str)
        .unwrap_or("start");
    let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
    match command {
        "pause" => jobs::set_paused(&state, &name, true).await?,
        "resume" => jobs::set_paused(&state, &name, false).await?,
        "empty" => jobs::empty_queue(&state, &name).await?,
        "clear-failed" => jobs::clear_failed(&state, &name).await?,
        "start" => jobs::start_queue(&state, &name, force).await?,
        _ => return Err(ApiError::BadRequest("Invalid queue command".to_string())),
    }
    Ok(Json(jobs::queue_counts(&state, &name).await?))
}

pub async fn create_job(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_admin()?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Invalid job name".to_string()))?;
    let (queue, job_name, data) = match name {
        "tag-cleanup" => ("backgroundTask", "TagCleanup", Value::Null),
        "person-cleanup" => ("backgroundTask", "PersonCleanup", Value::Null),
        "user-cleanup" => ("backgroundTask", "UserDeleteCheck", Value::Null),
        "memory-cleanup" => ("backgroundTask", "MemoryCleanup", Value::Null),
        "memory-create" => ("backgroundTask", "MemoryGenerate", Value::Null),
        "backup-database" => ("backupDatabase", "DatabaseBackup", Value::Null),
        "integrity-missing-files" => (
            "integrityCheck",
            "IntegrityMissingFilesQueueAll",
            Value::Null,
        ),
        "integrity-untracked-files" => (
            "integrityCheck",
            "IntegrityUntrackedFilesQueueAll",
            Value::Null,
        ),
        "integrity-checksum-mismatch" => ("integrityCheck", "IntegrityChecksumFiles", Value::Null),
        "integrity-missing-files-refresh" => (
            "integrityCheck",
            "IntegrityMissingFilesQueueAll",
            json!({ "refreshOnly": true }),
        ),
        "integrity-untracked-files-refresh" => (
            "integrityCheck",
            "IntegrityUntrackedFilesQueueAll",
            json!({ "refreshOnly": true }),
        ),
        "integrity-checksum-mismatch-refresh" => (
            "integrityCheck",
            "IntegrityChecksumFiles",
            json!({ "refreshOnly": true }),
        ),
        "integrity-missing-files-delete-all" => (
            "integrityCheck",
            "IntegrityDeleteReportType",
            json!({ "type": "missing_file" }),
        ),
        "integrity-untracked-files-delete-all" => (
            "integrityCheck",
            "IntegrityDeleteReportType",
            json!({ "type": "untracked_file" }),
        ),
        "integrity-checksum-mismatch-delete-all" => (
            "integrityCheck",
            "IntegrityDeleteReportType",
            json!({ "type": "checksum_mismatch" }),
        ),
        _ => return Err(ApiError::BadRequest("Invalid job name".to_string())),
    };
    jobs::enqueue(&state, queue, job_name, data).await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn queue_jobs_list(auth: crate::auth::CurrentAuth) -> ApiResult<Json<Value>> {
    auth.require_admin()?;
    auth.require_permission("queueJob.read")?;
    let _ = auth;
    Ok(Json(json!([])))
}

pub async fn queue_jobs_delete(auth: crate::auth::CurrentAuth) -> ApiResult<EmptyResponse> {
    auth.require_admin()?;
    auth.require_permission("queueJob.delete")?;
    let _ = auth;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}
