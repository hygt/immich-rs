use axum::Json;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth, get_user_by_id};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

// ---------- Partners ----------

async fn partner_user_ids(state: &AppState, user_id: &str) -> ApiResult<Vec<(String, bool)>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT sharedById, sharedWithId, inTimeline FROM partner WHERE sharedById = ?1 OR sharedWithId = ?1",
            vec![turso::Value::Text(user_id.to_string())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let shared_by = crate::db::text(&row, 0)?;
        let shared_with = crate::db::text(&row, 1)?;
        let in_timeline = crate::db::bool_int(&row, 2)?;
        let other = if shared_by == user_id {
            shared_with
        } else {
            shared_by
        };
        out.push((other, in_timeline));
    }
    Ok(out)
}

pub async fn list_partners(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("partner.read")?;
    let query = raw.unwrap_or_default();
    let direction =
        auth::query_param(&query, "direction").unwrap_or_else(|| "shared-by".to_string());
    let conn = state.db.connect().await?;
    let sql = if direction == "shared-by" {
        "SELECT sharedWithId, inTimeline FROM partner WHERE sharedById = ?1"
    } else {
        "SELECT sharedById, inTimeline FROM partner WHERE sharedWithId = ?1"
    };
    let mut rows = conn
        .query(sql, vec![turso::Value::Text(auth.user.id.clone())])
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let other_id = crate::db::text(&row, 0)?;
        let in_timeline = crate::db::bool_int(&row, 1)?;
        if let Some(user) = get_user_by_id(&state, &other_id, true).await? {
            let mut value = user.to_user_response();
            value["inTimeline"] = Value::Bool(in_timeline);
            out.push(value);
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn create_partner(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("partner.create")?;
    let shared_with_id = body
        .get("sharedWithId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?
        .to_string();
    let target = get_user_by_id(&state, &shared_with_id, false)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Invalid user".to_string()))?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT 1 FROM partner WHERE sharedById = ?1 AND sharedWithId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(shared_with_id.clone()),
            ],
        )
        .await?;
    if rows.next().await?.is_some() {
        return Err(ApiError::BadRequest("Partner already exists".to_string()));
    }
    let now = auth::now_iso();
    conn.execute(
        "INSERT INTO partner (sharedById, sharedWithId, createdAt, createId, updatedAt, inTimeline, updateId) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
        vec![
            turso::Value::Text(auth.user.id.clone()),
            turso::Value::Text(shared_with_id),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(now),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    let mut user = target.to_user_response();
    user["inTimeline"] = Value::Bool(false);
    Ok((StatusCode::CREATED, Json(user)))
}

pub async fn update_partner(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(shared_by_id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("partner.update")?;
    let in_timeline = body
        .get("inTimeline")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE partner SET inTimeline = ?1, updatedAt = ?2, updateId = ?3 WHERE sharedById = ?4 AND sharedWithId = ?5",
        vec![
            turso::Value::Integer(i64::from(in_timeline)),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(shared_by_id.clone()),
            turso::Value::Text(auth.user.id.clone()),
        ],
    )
    .await?;
    let user = get_user_by_id(&state, &shared_by_id, true)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Partner not found".to_string()))?;
    let mut value = user.to_user_response();
    value["inTimeline"] = Value::Bool(in_timeline);
    Ok(Json(value))
}

pub async fn remove_partner(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(shared_with_id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("partner.delete")?;
    let conn = state.db.connect().await?;
    let rows = conn
        .execute(
            "DELETE FROM partner WHERE sharedById = ?1 AND sharedWithId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(shared_with_id),
            ],
        )
        .await?;
    if rows == 0 {
        return Err(ApiError::BadRequest("Partner not found".to_string()));
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

// ---------- People ----------

fn person_json(group_id: &str, row: &turso::Row) -> ApiResult<Value> {
    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), Value::String(group_id.to_string()));
    map.insert("name".to_string(), Value::String(crate::db::text(row, 0)?));
    map.insert(
        "birthDate".to_string(),
        crate::db::opt_text(row, 1)?
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    map.insert(
        "thumbnailPath".to_string(),
        Value::String(crate::db::text(row, 2)?),
    );
    map.insert(
        "isHidden".to_string(),
        Value::Bool(crate::db::bool_int(row, 3)?),
    );
    map.insert(
        "isFavorite".to_string(),
        Value::Bool(crate::db::bool_int(row, 4)?),
    );
    if let Some(color) = crate::db::opt_text(row, 5)? {
        map.insert("color".to_string(), Value::String(color));
    }
    map.insert(
        "updatedAt".to_string(),
        Value::String(crate::db::text(row, 6)?),
    );
    map.insert("otherPeople".to_string(), Value::Array(Vec::new()));
    map.insert("sharedBy".to_string(), Value::Array(Vec::new()));
    map.insert("sharedWith".to_string(), Value::Array(Vec::new()));
    Ok(Value::Object(map))
}

fn person_from_parts(
    id: String,
    name: String,
    birth_date: Option<String>,
    thumbnail_path: String,
    is_hidden: bool,
    is_favorite: bool,
    color: Option<String>,
    updated_at: String,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), Value::String(id));
    map.insert("name".to_string(), Value::String(name));
    map.insert(
        "birthDate".to_string(),
        birth_date.map(Value::String).unwrap_or(Value::Null),
    );
    map.insert("thumbnailPath".to_string(), Value::String(thumbnail_path));
    map.insert("isHidden".to_string(), Value::Bool(is_hidden));
    map.insert("isFavorite".to_string(), Value::Bool(is_favorite));
    if let Some(color) = color {
        map.insert("color".to_string(), Value::String(color));
    }
    map.insert("updatedAt".to_string(), Value::String(updated_at));
    map.insert("otherPeople".to_string(), Value::Array(Vec::new()));
    map.insert("sharedBy".to_string(), Value::Array(Vec::new()));
    map.insert("sharedWith".to_string(), Value::Array(Vec::new()));
    Value::Object(map)
}

pub async fn list_people(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("person.read")?;
    let query = raw.unwrap_or_default();
    let with_hidden = auth::query_param(&query, "withHidden")
        .map(|value| value == "true" || value == "1")
        .unwrap_or(false);
    let page = auth::query_param(&query, "page")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let size = auth::query_param(&query, "size")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(500)
        .clamp(1, 1000);
    let config = crate::routes_config::current_config(&state).await?;
    let min_faces = config
        .pointer("/machineLearning/facialRecognition/minFaces")
        .and_then(Value::as_i64)
        .unwrap_or(3);
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT p.personGroupId, p.name, p.birthDate, p.thumbnailPath, p.isHidden, p.isFavorite, p.color, p.updatedAt, p.createdAt, COUNT(af.id) AS faceCount
             FROM person p LEFT JOIN asset_face af ON af.personGroupId = p.personGroupId AND af.ownerId = ?1
             WHERE p.ownerId = ?1
             GROUP BY p.personGroupId
             HAVING p.name != '' OR COUNT(af.id) >= ?2
             ORDER BY p.isHidden ASC, p.isFavorite DESC, (p.name = '') ASC, COUNT(af.id) DESC, p.name ASC, p.createdAt ASC, p.personGroupId ASC",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Integer(min_faces),
            ],
        )
        .await?;
    let mut all_people = Vec::new();
    while let Some(row) = rows.next().await? {
        let group_id = crate::db::text(&row, 0)?;
        let is_hidden = crate::db::bool_int(&row, 4)?;
        let json = person_from_parts(
            group_id,
            crate::db::text(&row, 1)?,
            crate::db::opt_text(&row, 2)?,
            crate::db::text(&row, 3)?,
            is_hidden,
            crate::db::bool_int(&row, 5)?,
            crate::db::opt_text(&row, 6)?,
            crate::db::text(&row, 7)?,
        );
        all_people.push((is_hidden, json));
    }
    let total = all_people.len() as i64;
    let hidden = all_people
        .iter()
        .filter(|(is_hidden, _)| *is_hidden)
        .count() as i64;
    let filtered: Vec<Value> = all_people
        .into_iter()
        .filter(|(is_hidden, _)| with_hidden || !*is_hidden)
        .map(|(_, person)| person)
        .collect();
    let start = ((page - 1) * size) as usize;
    let end = (start + size as usize).min(filtered.len());
    let people: Vec<Value> = if start < filtered.len() {
        filtered[start..end].to_vec()
    } else {
        Vec::new()
    };
    let has_next_page = end < filtered.len();
    Ok(Json(json!({
        "people": people,
        "total": total,
        "hidden": hidden,
        "hasNextPage": has_next_page
    })))
}

pub async fn person_statistics(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("person.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT 1 FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(id.clone()),
            ],
        )
        .await?;
    if rows.next().await?.is_none() {
        return Err(ApiError::BadRequest("Person not found".to_string()));
    }
    drop(rows);
    let mut rows = conn
        .query(
            "SELECT COUNT(DISTINCT af.assetId) FROM asset_face af JOIN asset a ON a.id = af.assetId WHERE af.personGroupId = ?1 AND a.ownerId = ?2 AND a.deletedAt IS NULL",
            vec![
                turso::Value::Text(id),
                turso::Value::Text(auth.user.id.clone()),
            ],
        )
        .await?;
    let assets = match rows.next().await? {
        Some(row) => crate::db::integer(&row, 0)?,
        None => 0,
    };
    Ok(Json(json!({ "assets": assets })))
}

pub async fn merge_person(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("person.update")?;
    let ids: Vec<String> = body
        .get("ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    if ids.iter().any(|item| item == &id) {
        return Err(ApiError::BadRequest(
            "Cannot merge a person into themselves".to_string(),
        ));
    }
    let conn = state.db.connect().await?;
    for other in &ids {
        conn.execute(
            "UPDATE asset_face SET personGroupId = ?1 WHERE personGroupId = ?2",
            vec![
                turso::Value::Text(id.clone()),
                turso::Value::Text(other.clone()),
            ],
        )
        .await?;
        conn.execute(
            "DELETE FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(other.clone()),
            ],
        )
        .await?;
    }
    get_person(State(state), auth, Path(id)).await
}

pub async fn merge_people(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    let ids: Vec<String> = body
        .get("ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let Some(first) = ids.first().cloned() else {
        return Err(ApiError::BadRequest("Validation failed".to_string()));
    };
    let rest = ids[1..].to_vec();
    let response = merge_person(
        State(state),
        auth,
        Path(first),
        ApiJson(json!({ "ids": rest })),
    )
    .await?;
    Ok(Json(Value::Array(vec![response.0])))
}

pub async fn get_person(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("person.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT name, birthDate, thumbnailPath, isHidden, isFavorite, color, updatedAt FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(id.clone()),
            ],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::BadRequest("Person not found".to_string()))?;
    Ok(Json(person_json(&id, &row)?))
}

pub async fn create_person(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    auth.require_permission("person.create")?;
    let now = auth::now_iso();
    let group_cluster_id = uuid::Uuid::new_v4().to_string();
    let person_group_id = uuid::Uuid::new_v4().to_string();
    let conn = state.db.connect().await?;
    conn.execute(
        "INSERT INTO cluster_group (id, name, createdAt, updatedAt, updateId) VALUES (?1, NULL, ?2, ?3, ?4)",
        vec![
            turso::Value::Text(group_cluster_id.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    conn.execute(
        "INSERT INTO person_group (id, clusterGroupId, createdAt, createId, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        vec![
            turso::Value::Text(person_group_id.clone()),
            turso::Value::Text(group_cluster_id),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let birth_date = body.get("birthDate").and_then(Value::as_str);
    let is_hidden = body
        .get("isHidden")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_favorite = body
        .get("isFavorite")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let color = body.get("color").and_then(Value::as_str);
    conn.execute(
        "INSERT INTO person (ownerId, personGroupId, createdAt, updatedAt, name, thumbnailPath, isHidden, birthDate, isFavorite, color, updateId) VALUES (?1, ?2, ?3, ?4, ?5, '', ?6, ?7, ?8, ?9, ?10)",
        vec![
            turso::Value::Text(auth.user.id.clone()),
            turso::Value::Text(person_group_id.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(name.to_string()),
            turso::Value::Integer(i64::from(is_hidden)),
            birth_date.map(|value| turso::Value::Text(value.to_string())).unwrap_or(turso::Value::Null),
            turso::Value::Integer(i64::from(is_favorite)),
            color.map(|value| turso::Value::Text(value.to_string())).unwrap_or(turso::Value::Null),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
        ],
    )
    .await?;
    crate::text_index::refresh_person(&conn, &auth.user.id, &person_group_id).await?;
    let mut response = json!({
        "id": person_group_id,
        "name": name,
        "birthDate": birth_date,
        "thumbnailPath": "",
        "isHidden": is_hidden,
        "isFavorite": is_favorite,
        "updatedAt": now,
        "otherPeople": [],
        "sharedBy": [],
        "sharedWith": []
    });
    if let Some(color) = color {
        response["color"] = Value::String(color.to_string());
    }
    Ok((StatusCode::CREATED, Json(response)))
}

pub async fn update_person(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("person.update")?;
    let value = update_person_inner(&state, &auth, &id, &body).await?;
    Ok(Json(value))
}

async fn update_person_inner(
    state: &AppState,
    auth: &CurrentAuth,
    id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT name, birthDate, isHidden, isFavorite, color, thumbnailPath FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(id.to_string()),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Person not found".to_string()));
    };
    let mut name = crate::db::text(&row, 0)?;
    let mut birth_date = crate::db::opt_text(&row, 1)?;
    let mut is_hidden = crate::db::bool_int(&row, 2)?;
    let mut is_favorite = crate::db::bool_int(&row, 3)?;
    let mut color = crate::db::opt_text(&row, 4)?;
    let thumbnail_path = crate::db::text(&row, 5)?;
    drop(rows);
    if let Some(value) = body.get("name") {
        name = value.as_str().unwrap_or("").to_string();
    }
    if let Some(value) = body.get("birthDate") {
        birth_date = value.as_str().map(ToString::to_string);
    }
    if let Some(value) = body.get("isHidden").and_then(Value::as_bool) {
        is_hidden = value;
    }
    if let Some(value) = body.get("isFavorite").and_then(Value::as_bool) {
        is_favorite = value;
    }
    if let Some(value) = body.get("color") {
        color = value.as_str().map(ToString::to_string);
    }
    let mut face_asset_id: Option<String> = None;
    if let Some(asset_id) = body.get("featureFaceAssetId").and_then(Value::as_str) {
        let mut face_rows = conn
            .query(
                "SELECT id FROM asset_face WHERE assetId = ?1 AND personGroupId = ?2 AND deletedAt IS NULL AND isVisible = 1 LIMIT 1",
                vec![
                    turso::Value::Text(asset_id.to_string()),
                    turso::Value::Text(id.to_string()),
                ],
            )
            .await?;
        let Some(face_row) = face_rows.next().await? else {
            return Err(ApiError::BadRequest(
                "Invalid assetId for feature face or asset is offline".to_string(),
            ));
        };
        face_asset_id = Some(crate::db::text(&face_row, 0)?);
    }
    let now = auth::now_iso();
    if face_asset_id.is_some() {
        conn.execute(
            "UPDATE person SET name=?1, birthDate=?2, isHidden=?3, isFavorite=?4, color=?5, faceAssetId=?6, updatedAt=?7, updateId=?8 WHERE ownerId=?9 AND personGroupId=?10",
            vec![
                turso::Value::Text(name.clone()),
                birth_date
                    .clone()
                    .map(turso::Value::Text)
                    .unwrap_or(turso::Value::Null),
                turso::Value::Integer(i64::from(is_hidden)),
                turso::Value::Integer(i64::from(is_favorite)),
                color.clone().map(turso::Value::Text).unwrap_or(turso::Value::Null),
                turso::Value::Text(face_asset_id.clone().unwrap_or_default()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(id.to_string()),
            ],
        )
        .await?;
    } else {
        conn.execute(
            "UPDATE person SET name=?1, birthDate=?2, isHidden=?3, isFavorite=?4, color=?5, updatedAt=?6, updateId=?7 WHERE ownerId=?8 AND personGroupId=?9",
            vec![
                turso::Value::Text(name.clone()),
                birth_date
                    .clone()
                    .map(turso::Value::Text)
                    .unwrap_or(turso::Value::Null),
                turso::Value::Integer(i64::from(is_hidden)),
                turso::Value::Integer(i64::from(is_favorite)),
                color.clone().map(turso::Value::Text).unwrap_or(turso::Value::Null),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(id.to_string()),
            ],
        )
        .await?;
    }
    crate::text_index::refresh_person(&conn, &auth.user.id, id).await?;
    let value = person_from_parts(
        id.to_string(),
        name,
        birth_date,
        thumbnail_path,
        is_hidden,
        is_favorite,
        color,
        now,
    );
    Ok(value)
}

pub async fn update_people(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("person.update")?;
    let people = body
        .get("people")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ApiError::Validation(vec![json!({
                "path": "people",
                "message": "Invalid input",
            })])
        })?;
    let mut results = Vec::new();
    for item in people {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ApiError::Validation(vec![json!({
                    "path": "people",
                    "message": "Invalid input",
                })])
            })?
            .to_string();
        match update_person_inner(&state, &auth, &id, item).await {
            Ok(_) => results.push(json!({ "id": id, "success": true })),
            Err(_) => results.push(json!({ "id": id, "success": false, "error": "unknown" })),
        }
    }
    Ok(Json(Value::Array(results)))
}

pub async fn delete_people(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("person.delete")?;
    let ids = body
        .get("ids")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ApiError::Validation(vec![json!({
                "path": "ids",
                "message": "Invalid input",
            })])
        })?;
    let owner_id = body
        .get("userId")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| auth.user.id.clone());
    if owner_id != auth.user.id && !auth.user.is_admin {
        return Err(ApiError::Forbidden("No permission".to_string()));
    }
    let conn = state.db.connect().await?;
    for id in ids.iter().filter_map(Value::as_str) {
        conn.execute(
            "DELETE FROM asset_face WHERE personGroupId = ?1 AND ownerId = ?2",
            vec![
                turso::Value::Text(id.to_string()),
                turso::Value::Text(owner_id.clone()),
            ],
        )
        .await?;
        conn.execute(
            "DELETE FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(owner_id.clone()),
                turso::Value::Text(id.to_string()),
            ],
        )
        .await?;
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn delete_person(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("person.delete")?;
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM asset_face WHERE personGroupId = ?1",
        vec![turso::Value::Text(id.clone())],
    )
    .await?;
    conn.execute(
        "DELETE FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
        vec![
            turso::Value::Text(auth.user.id.clone()),
            turso::Value::Text(id),
        ],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn test_set_person_thumbnail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<EmptyResponse> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let conn = state.db.connect().await?;
    conn.execute(
        "UPDATE person SET thumbnailPath = '/my/awesome/thumbnail.jpg' WHERE personGroupId = ?1",
        vec![turso::Value::Text(id)],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn test_create_face(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    if !state.config.testing {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let group_id = body
        .get("personGroupId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let conn = state.db.connect().await?;
    let owner_id = match body.get("ownerId").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            let mut asset_rows = conn
                .query(
                    "SELECT ownerId FROM asset WHERE id = ?1",
                    vec![turso::Value::Text(asset_id.to_string())],
                )
                .await?;
            match asset_rows.next().await? {
                Some(row) => crate::db::text(&row, 0)?,
                None => String::new(),
            }
        }
    };
    conn.execute(
        "INSERT INTO asset_face (id, assetId, personGroupId, updatedAt, updateId, ownerId) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        vec![
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(group_id.to_string()),
            turso::Value::Text(auth::now_iso()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(owner_id),
        ],
    )
    .await?;
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn unused_partner_ids(state: &AppState, user: &str) -> ApiResult<Vec<(String, bool)>> {
    partner_user_ids(state, user).await
}

pub async fn person_thumbnail(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    auth.require_permission("person.read")?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT thumbnailPath FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(id),
            ],
        )
        .await?;
    let path = match rows.next().await? {
        Some(row) => crate::db::text(&row, 0)?,
        None => String::new(),
    };
    drop(rows);
    if path.is_empty() {
        return Err(ApiError::NotFound("Not found".to_string()));
    }
    let physical_path = crate::media_path::resolve_path(&state, &path);
    let bytes = match tokio::fs::read(&physical_path).await {
        Ok(bytes) => bytes,
        Err(_) => return Err(ApiError::NotFound("Not found".to_string())),
    };
    let extension = std::path::Path::new(&path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("jpeg")
        .to_ascii_lowercase();
    let content_type = match extension.as_str() {
        "webp" => "image/webp",
        "png" => "image/png",
        _ => "image/jpeg",
    };
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(response)
}

pub async fn reassign_faces(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(person_group_id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("person.reassign")?;
    let mut rows = state
        .db
        .connect()
        .await?
        .query(
            "SELECT personGroupId FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(person_group_id.clone()),
            ],
        )
        .await?;
    let exists = rows.next().await?.is_some();
    drop(rows);
    if !exists {
        return Err(ApiError::BadRequest("Person not found".to_string()));
    }
    let items = body
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let conn = state.db.connect().await?;
    let mut response = Vec::new();
    for item in items {
        let face_person_id = item.get("personId").and_then(Value::as_str).unwrap_or("");
        let asset_id = item.get("assetId").and_then(Value::as_str).unwrap_or("");
        let mut face_rows = conn
            .query(
                "SELECT af.id FROM asset_face af JOIN asset a ON a.id = af.assetId WHERE af.assetId = ?1 AND af.personGroupId = ?2 AND af.deletedAt IS NULL AND a.ownerId = ?3",
                vec![
                    turso::Value::Text(asset_id.to_string()),
                    turso::Value::Text(face_person_id.to_string()),
                    turso::Value::Text(auth.user.id.clone()),
                ],
            )
            .await?;
        let mut face_ids = Vec::new();
        while let Some(row) = face_rows.next().await? {
            face_ids.push(crate::db::text(&row, 0)?);
        }
        drop(face_rows);
        for face_id in face_ids {
            conn.execute(
                "UPDATE asset_face SET personGroupId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
                vec![
                    turso::Value::Text(person_group_id.clone()),
                    turso::Value::Text(auth::now_iso()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(face_id.clone()),
                ],
            )
            .await?;
            let mut feature_rows = conn
                .query(
                    "SELECT faceAssetId FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
                    vec![
                        turso::Value::Text(auth.user.id.clone()),
                        turso::Value::Text(person_group_id.clone()),
                    ],
                )
                .await?;
            let feature = match feature_rows.next().await? {
                Some(row) => crate::db::opt_text(&row, 0)?,
                None => None,
            };
            drop(feature_rows);
            if feature.is_none() {
                conn.execute(
                    "UPDATE person SET faceAssetId = ?1, updatedAt = ?2, updateId = ?3 WHERE ownerId = ?4 AND personGroupId = ?5",
                    vec![
                        turso::Value::Text(face_id),
                        turso::Value::Text(auth::now_iso()),
                        turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                        turso::Value::Text(auth.user.id.clone()),
                        turso::Value::Text(person_group_id.clone()),
                    ],
                )
                .await?;
            }
        }
        let person = get_person_value(&state, &auth.user.id, &person_group_id).await?;
        response.push(person);
    }
    Ok(Json(Value::Array(response)))
}

async fn get_person_value(state: &AppState, owner_id: &str, id: &str) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT personGroupId, name, birthDate, thumbnailPath, isHidden, isFavorite, color, updatedAt FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Text(id.to_string()),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Person not found".to_string()));
    };
    crate::routes_faces::person_json_from_row(&row, 0)
}
