use axum::Json;
use axum::extract::{RawQuery, State};
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::db::{integer, opt_real, opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub async fn map_markers(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("map.read")?;
    let query = raw.unwrap_or_default();
    let with_partners = auth::query_param(&query, "withPartners")
        .map(|value| value == "true" || value == "1")
        .unwrap_or(false);
    let visibility_filter = auth::query_param(&query, "visibility");
    let is_archived =
        auth::query_param(&query, "isArchived").map(|value| value == "true" || value == "1");
    let is_favorite =
        auth::query_param(&query, "isFavorite").map(|value| value == "true" || value == "1");
    let mut owner_ids = vec![auth.user.id.clone()];
    if with_partners {
        let conn = state.db.connect().await?;
        let mut rows = conn
            .query(
                "SELECT sharedById, sharedWithId FROM partner WHERE sharedById = ?1 OR sharedWithId = ?1",
                vec![turso::Value::Text(auth.user.id.clone())],
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let shared_by = text(&row, 0)?;
            let shared_with = text(&row, 1)?;
            let other = if shared_by == auth.user.id {
                shared_with
            } else {
                shared_by
            };
            if !owner_ids.contains(&other) {
                owner_ids.push(other);
            }
        }
    }
    let conn = state.db.connect().await?;
    let mut conditions = vec![
        "a.deletedAt IS NULL".to_string(),
        "e.latitude IS NOT NULL".to_string(),
        "e.longitude IS NOT NULL".to_string(),
    ];
    if let Some(visibility) = &visibility_filter {
        conditions.push(format!(
            "a.visibility = '{}'",
            visibility.replace('\'', "''")
        ));
    } else if is_archived == Some(true) {
        let owner = auth.user.id.replace('\'', "''");
        conditions.push(format!(
            "(a.visibility = 'timeline' OR (a.ownerId = '{owner}' AND a.visibility = 'archive'))"
        ));
    } else {
        conditions.push("a.visibility = 'timeline'".to_string());
    }
    if let Some(favorite) = is_favorite {
        conditions.push(format!("a.isFavorite = {}", i64::from(favorite)));
    }
    let placeholders = (0..owner_ids.len())
        .map(|index| format!("?{}", index + 1))
        .collect::<Vec<_>>()
        .join(", ");
    conditions.push(format!("a.ownerId IN ({placeholders})"));
    let sql = format!(
        "SELECT a.id, e.latitude, e.longitude, e.city, e.state, e.country FROM asset a INNER JOIN asset_exif e ON e.assetId = a.id WHERE {} ORDER BY a.fileCreatedAt DESC",
        conditions.join(" AND ")
    );
    let params = owner_ids
        .into_iter()
        .map(turso::Value::Text)
        .collect::<Vec<_>>();
    let mut rows = conn.query(sql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(json!({
            "id": text(&row, 0)?,
            "lat": opt_real(&row, 1)?,
            "lon": opt_real(&row, 2)?,
            "city": opt_text(&row, 3)?,
            "state": opt_text(&row, 4)?,
            "country": opt_text(&row, 5)?,
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn reverse_geocode(auth: CurrentAuth, RawQuery(raw): RawQuery) -> ApiResult<Json<Value>> {
    auth.require_permission("map.search")?;
    let query = raw.unwrap_or_default();
    let latitude = auth::query_param(&query, "lat")
        .and_then(|value| value.parse::<f64>().ok())
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let longitude = auth::query_param(&query, "lon")
        .and_then(|value| value.parse::<f64>().ok())
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let results = match crate::geodata::reverse_geocode(latitude, longitude) {
        Some(result) => vec![json!({
            "city": result.city,
            "state": result.state,
            "country": result.country,
        })],
        None => Vec::new(),
    };
    Ok(Json(Value::Array(results)))
}

#[allow(dead_code)]
fn _unused(_: usize) {
    let _ = integer;
}
