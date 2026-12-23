use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::error::ApiResult;
use crate::state::AppState;

static PROCESS_START: LazyLock<Instant> = LazyLock::new(Instant::now);
static REQUEST_COUNT: AtomicU64 = AtomicU64::new(0);
static ERROR_COUNT: AtomicU64 = AtomicU64::new(0);
static REQUEST_MICROS: AtomicU64 = AtomicU64::new(0);

pub async fn middleware(request: axum::extract::Request, next: Next) -> Response {
    let started = Instant::now();
    let mut response = next.run(request).await;
    let elapsed = started.elapsed().as_micros() as u64;
    REQUEST_COUNT.fetch_add(1, Ordering::Relaxed);
    REQUEST_MICROS.fetch_add(elapsed, Ordering::Relaxed);
    if response.status().is_server_error() {
        ERROR_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    let headers = response.headers_mut();
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::HeaderName::from_static("permissions-policy"), "camera=(), microphone=(), geolocation=()"),
    ] {
        if !headers.contains_key(&name) {
            headers.insert(name, HeaderValue::from_static(value));
        }
    }
    response
}

pub async fn healthz() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

pub async fn readyz(State(state): State<AppState>) -> Response {
    let db_ok = match state.db.connect().await {
        Ok(conn) => match conn.query("SELECT 1", ()).await {
            Ok(mut rows) => {
                let ok = rows.next().await.ok().flatten().is_some();
                drop(rows);
                ok
            }
            Err(_) => false,
        },
        Err(_) => false,
    };
    let maintenance = crate::maintenance::is_active(&state).await.unwrap_or(false);
    let status = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "status": if db_ok { "ready" } else { "not_ready" },
            "database": db_ok,
            "maintenanceMode": maintenance,
        })),
    )
        .into_response()
}

async fn scalar(conn: &turso::Connection, sql: &str) -> ApiResult<i64> {
    let mut rows = conn.query(sql, ()).await?;
    let value = match rows.next().await? {
        Some(row) => crate::db::integer(&row, 0)?,
        None => 0,
    };
    Ok(value)
}

pub async fn metrics(State(state): State<AppState>) -> Response {
    let mut lines = Vec::new();
    lines.push("# HELP immich_build_info Immich server build information".to_string());
    lines.push("# TYPE immich_build_info gauge".to_string());
    lines.push(format!(
        "immich_build_info{{version=\"{}\",build=\"{}\"}} 1",
        env!("CARGO_PKG_VERSION"),
        sanitize_label(&state.config.build)
    ));
    lines.push("# HELP immich_uptime_seconds Process uptime in seconds".to_string());
    lines.push("# TYPE immich_uptime_seconds gauge".to_string());
    lines.push(format!(
        "immich_uptime_seconds {:.3}",
        PROCESS_START.elapsed().as_secs_f64()
    ));
    lines.push("# HELP immich_http_requests_total Total HTTP requests".to_string());
    lines.push("# TYPE immich_http_requests_total counter".to_string());
    lines.push(format!(
        "immich_http_requests_total {}",
        REQUEST_COUNT.load(Ordering::Relaxed)
    ));
    lines.push("# HELP immich_http_errors_total Total HTTP 5xx responses".to_string());
    lines.push("# TYPE immich_http_errors_total counter".to_string());
    lines.push(format!(
        "immich_http_errors_total {}",
        ERROR_COUNT.load(Ordering::Relaxed)
    ));
    lines.push("# HELP immich_http_request_duration_seconds_sum Total request duration".to_string());
    lines.push("# TYPE immich_http_request_duration_seconds_sum counter".to_string());
    lines.push(format!(
        "immich_http_request_duration_seconds_sum {:.6}",
        REQUEST_MICROS.load(Ordering::Relaxed) as f64 / 1_000_000.0
    ));
    lines.push("# HELP immich_http_request_duration_seconds_count Request count for duration".to_string());
    lines.push("# TYPE immich_http_request_duration_seconds_count counter".to_string());
    lines.push(format!(
        "immich_http_request_duration_seconds_count {}",
        REQUEST_COUNT.load(Ordering::Relaxed)
    ));
    if let Ok(conn) = state.db.connect().await {
        if let Ok(value) = scalar(&conn, "SELECT COUNT(*) FROM asset WHERE deletedAt IS NULL").await {
            lines.push("# TYPE immich_assets_total gauge".to_string());
            lines.push(format!("immich_assets_total {value}"));
        }
        if let Ok(value) = scalar(&conn, "SELECT COUNT(*) FROM user WHERE deletedAt IS NULL").await {
            lines.push("# TYPE immich_users_total gauge".to_string());
            lines.push(format!("immich_users_total {value}"));
        }
        if let Ok(value) = scalar(&conn, "SELECT COUNT(*) FROM asset_face WHERE deletedAt IS NULL").await {
            lines.push("# TYPE immich_faces_total gauge".to_string());
            lines.push(format!("immich_faces_total {value}"));
        }
        if let Ok(mut rows) = conn
            .query(
                "SELECT queue, status, COUNT(*) FROM job_queue GROUP BY queue, status",
                (),
            )
            .await
        {
            lines.push("# TYPE immich_jobs gauge".to_string());
            while let Ok(Some(row)) = rows.next().await {
                let queue = crate::db::text(&row, 0).unwrap_or_default();
                let status = crate::db::text(&row, 1).unwrap_or_default();
                let count = crate::db::integer(&row, 2).unwrap_or(0);
                lines.push(format!(
                    "immich_jobs{{queue=\"{}\",status=\"{}\"}} {count}",
                    sanitize_label(&queue),
                    sanitize_label(&status)
                ));
            }
            drop(rows);
        }
        if let Ok(mut rows) = conn
            .query(
                "SELECT name, paused FROM job_queue_state",
                (),
            )
            .await
        {
            lines.push("# TYPE immich_queue_paused gauge".to_string());
            while let Ok(Some(row)) = rows.next().await {
                let name = crate::db::text(&row, 0).unwrap_or_default();
                let paused = crate::db::integer(&row, 1).unwrap_or(0);
                lines.push(format!(
                    "immich_queue_paused{{queue=\"{}\"}} {paused}",
                    sanitize_label(&name)
                ));
            }
            drop(rows);
        }
        if let Ok(mut rows) = conn
            .query(
                "SELECT kind, generation, entryCount, builtGeneration FROM vector_index_state",
                (),
            )
            .await
        {
            lines.push("# TYPE immich_vector_index_generation gauge".to_string());
            lines.push("# TYPE immich_vector_index_built_generation gauge".to_string());
            lines.push("# TYPE immich_vector_index_entries gauge".to_string());
            while let Ok(Some(row)) = rows.next().await {
                let kind = sanitize_label(&crate::db::text(&row, 0).unwrap_or_default());
                let generation = crate::db::integer(&row, 1).unwrap_or(0);
                let entries = crate::db::integer(&row, 2).unwrap_or(0);
                let built = crate::db::integer(&row, 3).unwrap_or(0);
                lines.push(format!(
                    "immich_vector_index_generation{{kind=\"{kind}\"}} {generation}"
                ));
                lines.push(format!(
                    "immich_vector_index_built_generation{{kind=\"{kind}\"}} {built}"
                ));
                lines.push(format!(
                    "immich_vector_index_entries{{kind=\"{kind}\"}} {entries}"
                ));
            }
            drop(rows);
        }
    }
    lines.push("# TYPE immich_maintenance_mode gauge".to_string());
    lines.push(format!(
        "immich_maintenance_mode {}",
        i64::from(crate::maintenance::is_active(&state).await.unwrap_or(false))
    ));
    let body = format!("{}\n", lines.join("\n"));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn sanitize_label(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character == '"' || character == '\\' || character == '\n' {
                '_'
            } else {
                character
            }
        })
        .collect()
}
