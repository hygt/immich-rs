use axum::Json;
use axum::extract::{RawQuery, State};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::db::{integer, opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

struct TimelineFilters {
    owner_ids: Vec<String>,
    visibility: String,
    is_trashed: bool,
    album_id: Option<String>,
    person_id: Option<String>,
    tag_id: Option<String>,
    is_favorite: Option<bool>,
    order_by: String,
    order: String,
    with_stacked: bool,
    with_coordinates: bool,
    has_coordinates: Option<bool>,
    bbox: Option<(f64, f64, f64, f64)>,
}

impl TimelineFilters {
    fn where_clause(&self, alias: &str) -> (String, Vec<turso::Value>) {
        let mut conditions = Vec::new();
        let mut params = Vec::new();
        macro_rules! push {
            ($condition:expr, $value:expr) => {{
                params.push($value);
                conditions.push($condition.replace('?', &format!("?{}", params.len())));
            }};
        }
        if self.is_trashed {
            conditions.push(format!(
                "{alias}.deletedAt IS NOT NULL AND {alias}.status != 'deleted'"
            ));
        } else {
            conditions.push(format!("{alias}.deletedAt IS NULL"));
        }
        push!(
            format!("{alias}.visibility = ?"),
            turso::Value::Text(self.visibility.clone())
        );
        if let Some(album_id) = &self.album_id {
            push!(
                format!(
                    "EXISTS (SELECT 1 FROM album_asset aa WHERE aa.assetId = {alias}.id AND aa.albumId = ?)"
                ),
                turso::Value::Text(album_id.clone())
            );
        }
        if let Some(person_id) = &self.person_id {
            push!(
                format!(
                    "EXISTS (SELECT 1 FROM asset_face af WHERE af.assetId = {alias}.id AND af.personGroupId = ? AND af.deletedAt IS NULL)"
                ),
                turso::Value::Text(person_id.clone())
            );
        }
        if let Some(tag_id) = &self.tag_id {
            push!(
                format!(
                    "EXISTS (SELECT 1 FROM tag_asset ta JOIN tag_closure tc ON tc.id_descendant = ta.tagId WHERE ta.assetId = {alias}.id AND tc.id_ancestor = ?)"
                ),
                turso::Value::Text(tag_id.clone())
            );
        }
        if let Some(favorite) = self.is_favorite {
            push!(
                format!("{alias}.isFavorite = ?"),
                turso::Value::Integer(i64::from(favorite))
            );
        }
        if self.with_stacked {
            conditions.push(format!("({alias}.stackId IS NULL OR EXISTS (SELECT 1 FROM stack s WHERE s.id = {alias}.stackId AND s.primaryAssetId = {alias}.id))"));
        }
        if let Some(has_coordinates) = self.has_coordinates {
            let exists = format!(
                "EXISTS (SELECT 1 FROM asset_exif e WHERE e.assetId = {alias}.id AND e.latitude IS NOT NULL AND e.longitude IS NOT NULL)"
            );
            let not_exists = format!(
                "EXISTS (SELECT 1 FROM asset_exif e WHERE e.assetId = {alias}.id AND (e.latitude IS NULL OR e.longitude IS NULL))"
            );
            conditions.push(if has_coordinates { exists } else { not_exists });
        }
        if let Some((west, south, east, north)) = self.bbox {
            let mut add = |sql: String, value: f64| {
                params.push(turso::Value::Real(value));
                conditions.push(sql.replace("?", &format!("?{}", params.len())));
            };
            add(
                format!(
                    "EXISTS (SELECT 1 FROM asset_exif e WHERE e.assetId = {alias}.id AND e.longitude >= ?)"
                ),
                west,
            );
            add(format!("e.longitude <= ? AND e.assetId = {alias}.id"), east);
            add(format!("e.latitude >= ? AND e.assetId = {alias}.id"), south);
            add(format!("e.latitude <= ? AND e.assetId = {alias}.id"), north);
            conditions.push(format!("EXISTS (SELECT 1 FROM asset_exif e WHERE e.assetId = {alias}.id AND e.longitude BETWEEN {} AND {} AND e.latitude BETWEEN {} AND {})",
                params.len() - 3, params.len() - 2, params.len() - 1, params.len()));
        }
        let owner_placeholders = self
            .owner_ids
            .iter()
            .map(|owner| {
                params.push(turso::Value::Text(owner.clone()));
                format!("?{}", params.len())
            })
            .collect::<Vec<_>>()
            .join(", ");
        conditions.push(format!("{alias}.ownerId IN ({owner_placeholders})"));
        (conditions.join(" AND "), params)
    }

    fn date_column(&self) -> &'static str {
        if self.order_by == "createdAt" {
            "createdAt"
        } else {
            "localDateTime"
        }
    }
}

async fn build_filters(
    state: &AppState,
    auth: &CurrentAuth,
    query: &str,
) -> ApiResult<TimelineFilters> {
    let with_partners = matches!(
        auth::query_param(query, "withPartners").as_deref(),
        Some("true" | "1")
    );
    let user_id = auth::query_param(query, "userId").unwrap_or_else(|| auth.user.id.clone());
    let mut owner_ids = vec![user_id.clone()];
    if with_partners || user_id != auth.user.id {
        if user_id != auth.user.id {
            let conn = state.db.connect().await?;
            let mut rows = conn
                .query(
                    "SELECT 1 FROM partner WHERE (sharedById = ?1 AND sharedWithId = ?2) OR (sharedById = ?2 AND sharedWithId = ?1)",
                    vec![
                        turso::Value::Text(auth.user.id.clone()),
                        turso::Value::Text(user_id.clone()),
                    ],
                )
                .await?;
            if rows.next().await?.is_none() {
                return Err(ApiError::BadRequest(
                    "Not found or no timeline.read access".to_string(),
                ));
            }
        }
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
    }
    let is_trashed = matches!(
        auth::query_param(query, "isTrashed").as_deref(),
        Some("true" | "1")
    );
    let visibility =
        auth::query_param(query, "visibility").unwrap_or_else(|| "timeline".to_string());
    let is_favorite =
        auth::query_param(query, "isFavorite").and_then(|value| match value.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        });
    let bbox = auth::query_param(query, "bbox").and_then(|value| {
        let parts: Vec<f64> = value
            .split(',')
            .filter_map(|part| part.parse::<f64>().ok())
            .collect();
        if parts.len() == 4 {
            Some((parts[0], parts[1], parts[2], parts[3]))
        } else {
            None
        }
    });
    let has_coordinates =
        auth::query_param(query, "hasCoordinates").and_then(|value| match value.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        });
    Ok(TimelineFilters {
        owner_ids,
        visibility,
        is_trashed,
        album_id: auth::query_param(query, "albumId"),
        person_id: auth::query_param(query, "personId"),
        tag_id: auth::query_param(query, "tagId"),
        is_favorite,
        order_by: auth::query_param(query, "orderBy").unwrap_or_else(|| "takenAt".to_string()),
        order: auth::query_param(query, "order").unwrap_or_else(|| "desc".to_string()),
        with_stacked: matches!(
            auth::query_param(query, "withStacked").as_deref(),
            Some("true" | "1")
        ),
        with_coordinates: matches!(
            auth::query_param(query, "withCoordinates").as_deref(),
            Some("true" | "1")
        ),
        has_coordinates,
        bbox,
    })
}

pub async fn get_time_buckets(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let query = raw.unwrap_or_default();
    let filters = build_filters(&state, &auth, &query).await?;
    let (where_sql, params) = filters.where_clause("a");
    let date_column = filters.date_column();
    let direction = if filters.order == "asc" {
        "ASC"
    } else {
        "DESC"
    };
    let sql = format!(
        "SELECT substr(a.{date_column}, 1, 7) AS bucket, COUNT(*) FROM asset a WHERE {where_sql} GROUP BY bucket ORDER BY bucket {direction}"
    );
    let conn = state.db.connect().await?;
    let mut rows = conn.query(sql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(json!({
            "timeBucket": format!("{}-01", text(&row, 0)?),
            "count": integer(&row, 1)?,
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_time_bucket(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("asset.read")?;
    let query = raw.unwrap_or_default();
    let time_bucket = auth::query_param(&query, "timeBucket")
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let month = time_bucket.chars().take(7).collect::<String>();
    let filters = build_filters(&state, &auth, &query).await?;
    let (where_sql, mut params) = filters.where_clause("a");
    params.push(turso::Value::Text(month));
    let date_column = filters.date_column();
    let direction = if filters.order == "asc" {
        "ASC"
    } else {
        "DESC"
    };
    let sql = format!(
        "SELECT a.id, a.ownerId, a.type, a.width, a.height, a.isFavorite, a.visibility, a.deletedAt, a.thumbhash, a.createdAt, a.fileCreatedAt, a.localDateTime, a.duration, e.projectionType, a.livePhotoVideoId, a.stackId, e.city, e.country, e.latitude, e.longitude, (SELECT COUNT(*) FROM asset stacked WHERE stacked.stackId = a.stackId AND stacked.deletedAt IS NULL AND stacked.visibility = 'timeline') AS stacked_count FROM asset a LEFT JOIN asset_exif e ON e.assetId = a.id WHERE {where_sql} AND substr(a.{date_column}, 1, 7) = ?{n} ORDER BY a.{date_column} {direction}, a.fileCreatedAt {direction}, a.originalFileName {direction}",
        n = params.len()
    );
    let conn = state.db.connect().await?;
    let mut rows = conn.query(sql, params).await?;
    let mut ids = Vec::new();
    let mut owner_ids = Vec::new();
    let mut ratios = Vec::new();
    let mut is_favorites = Vec::new();
    let mut visibilities = Vec::new();
    let mut is_trashed = Vec::new();
    let mut is_images = Vec::new();
    let mut thumbhashes = Vec::new();
    let mut created_ats = Vec::new();
    let mut file_created_ats = Vec::new();
    let mut local_offsets = Vec::new();
    let mut durations = Vec::new();
    let mut stacks = Vec::new();
    let mut projection_types = Vec::new();
    let mut live_photo_ids = Vec::new();
    let mut cities = Vec::new();
    let mut countries = Vec::new();
    let mut latitudes = Vec::new();
    let mut longitudes = Vec::new();
    while let Some(row) = rows.next().await? {
        let id = text(&row, 0)?;
        let owner_id = text(&row, 1)?;
        let asset_type = text(&row, 2)?;
        let width = crate::db::opt_integer(&row, 3)?.unwrap_or(0);
        let height = crate::db::opt_integer(&row, 4)?.unwrap_or(0);
        let favorite = crate::db::bool_int(&row, 5)? && owner_id == auth.user.id;
        let visibility = text(&row, 6)?;
        let trashed = opt_text(&row, 7)?.is_some();
        let thumbhash = match row.get_value(8)? {
            turso::Value::Blob(value) => Some(BASE64.encode(value)),
            _ => None,
        };
        let created_at = text(&row, 9)?;
        let file_created_at = text(&row, 10)?;
        let local_date_time = text(&row, 11)?;
        let duration = crate::db::opt_integer(&row, 12)?;
        let projection_type = opt_text(&row, 13)?;
        let live_photo_id = opt_text(&row, 14)?;
        let stack_id = opt_text(&row, 15)?;
        let stack_count = integer(&row, 20)?;
        let local_parsed = auth::parse_iso(&local_date_time);
        let file_parsed = auth::parse_iso(&file_created_at);
        let offset = (local_parsed - file_parsed).num_seconds() as f64 / 3600.0;
        ids.push(id);
        owner_ids.push(owner_id);
        ratios.push(if width > 0 && height > 0 {
            (width as f64 / height as f64 * 1000.0).round() / 1000.0
        } else {
            1.0
        });
        is_favorites.push(favorite);
        visibilities.push(visibility);
        is_trashed.push(trashed);
        is_images.push(asset_type == "IMAGE");
        thumbhashes.push(thumbhash);
        created_ats.push(created_at);
        file_created_ats.push(file_created_at);
        local_offsets.push(offset);
        durations.push(duration);
        stacks.push(if filters.with_stacked {
            stack_id.map(|id| json!([id, stack_count]))
        } else {
            None
        });
        projection_types.push(projection_type);
        live_photo_ids.push(live_photo_id);
        if !filters.with_coordinates && cities.is_empty() {
            cities.push(opt_text(&row, 16)?);
            countries.push(opt_text(&row, 17)?);
        } else if filters.with_coordinates {
            cities.push(opt_text(&row, 16)?);
            countries.push(opt_text(&row, 17)?);
            latitudes.push(crate::db::opt_real(&row, 18)?);
            longitudes.push(crate::db::opt_real(&row, 19)?);
        }
    }
    let mut object = serde_json::Map::new();
    object.insert("id".to_string(), json!(ids));
    object.insert("ownerId".to_string(), json!(owner_ids));
    object.insert("ratio".to_string(), json!(ratios));
    object.insert("isFavorite".to_string(), json!(is_favorites));
    object.insert("visibility".to_string(), json!(visibilities));
    object.insert("isTrashed".to_string(), json!(is_trashed));
    object.insert("isImage".to_string(), json!(is_images));
    object.insert("thumbhash".to_string(), json!(thumbhashes));
    object.insert("createdAt".to_string(), json!(created_ats));
    object.insert("fileCreatedAt".to_string(), json!(file_created_ats));
    object.insert("localOffsetHours".to_string(), json!(local_offsets));
    object.insert("duration".to_string(), json!(durations));
    if filters.with_stacked {
        object.insert("stack".to_string(), json!(stacks));
    }
    object.insert("projectionType".to_string(), json!(projection_types));
    object.insert("livePhotoVideoId".to_string(), json!(live_photo_ids));
    object.insert("city".to_string(), json!(cities));
    object.insert("country".to_string(), json!(countries));
    if filters.with_coordinates {
        object.insert("latitude".to_string(), json!(latitudes));
        object.insert("longitude".to_string(), json!(longitudes));
    }
    Ok(Json(Value::Object(object)))
}
