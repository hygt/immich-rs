use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

async fn asset_owned_by(state: &AppState, auth: &CurrentAuth, asset_id: &str) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT ownerId FROM asset WHERE id = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest(
            "Not found or no asset.update access".to_string(),
        ));
    };
    let owner_id = crate::db::text(&row, 0)?;
    if owner_id != auth.user.id {
        return Err(ApiError::BadRequest(
            "Not found or no asset.update access".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn person_json_from_row(row: &turso::Row, start: usize) -> ApiResult<Value> {
    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), Value::String(crate::db::text(row, start)?));
    map.insert("name".to_string(), Value::String(crate::db::text(row, start + 1)?));
    map.insert(
        "birthDate".to_string(),
        crate::db::opt_text(row, start + 2)?
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    map.insert(
        "thumbnailPath".to_string(),
        Value::String(crate::db::text(row, start + 3)?),
    );
    map.insert(
        "isHidden".to_string(),
        Value::Bool(crate::db::bool_int(row, start + 4)?),
    );
    map.insert(
        "isFavorite".to_string(),
        Value::Bool(crate::db::bool_int(row, start + 5)?),
    );
    if let Some(color) = crate::db::opt_text(row, start + 6)? {
        map.insert("color".to_string(), Value::String(color));
    }
    map.insert(
        "updatedAt".to_string(),
        Value::String(crate::db::text(row, start + 7)?),
    );
    map.insert("otherPeople".to_string(), Value::Array(Vec::new()));
    map.insert("sharedBy".to_string(), Value::Array(Vec::new()));
    map.insert("sharedWith".to_string(), Value::Array(Vec::new()));
    Ok(Value::Object(map))
}


pub async fn get_faces(
    State(state): State<AppState>,
    auth: CurrentAuth,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<Value>> {
    auth.require_permission("face.read")?;
    let query = raw.unwrap_or_default();
    let id = auth::query_param(&query, "id")
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let conn = state.db.connect().await?;
    let mut owner_rows = conn
        .query(
            "SELECT ownerId FROM asset WHERE id = ?1 AND deletedAt IS NULL",
            vec![turso::Value::Text(id.clone())],
        )
        .await?;
    match owner_rows.next().await? {
        Some(row) => {
            let owner_id = crate::db::text(&row, 0)?;
            if owner_id != auth.user.id {
                return Err(ApiError::BadRequest(
                    "Not found or no asset.read access".to_string(),
                ));
            }
        }
        None => {
            return Err(ApiError::BadRequest(
                "Not found or no asset.read access".to_string(),
            ));
        }
    }
    drop(owner_rows);
    let mut rows = conn
        .query(
            "SELECT af.id, af.imageWidth, af.imageHeight, af.boundingBoxX1, af.boundingBoxY1, af.boundingBoxX2, af.boundingBoxY2, af.sourceType, p.personGroupId, p.name, p.birthDate, p.thumbnailPath, p.isHidden, p.isFavorite, p.color, p.updatedAt FROM asset_face af LEFT JOIN person p ON p.personGroupId = af.personGroupId AND p.ownerId = ?1 WHERE af.assetId = ?2 AND af.deletedAt IS NULL AND af.isVisible = 1 ORDER BY af.boundingBoxX1 ASC",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(id),
            ],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let person = match crate::db::opt_text(&row, 8)? {
            Some(_person_id) => Some(person_json_from_row(&row, 8)?),
            None => None,
        };
        out.push(json!({
            "id": crate::db::text(&row, 0)?,
            "imageWidth": crate::db::integer(&row, 1)?,
            "imageHeight": crate::db::integer(&row, 2)?,
            "boundingBoxX1": crate::db::integer(&row, 3)?,
            "boundingBoxY1": crate::db::integer(&row, 4)?,
            "boundingBoxX2": crate::db::integer(&row, 5)?,
            "boundingBoxY2": crate::db::integer(&row, 6)?,
            "sourceType": crate::db::text(&row, 7)?,
            "person": person.map(|value| {
                let mut value = value;
                if let Some(object) = value.as_object_mut() {
                    if let Some(id) = crate::db::opt_text(&row, 8).ok().flatten() {
                        object.insert("id".to_string(), Value::String(id));
                    }
                }
                value
            }).unwrap_or(Value::Null),
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn create_face(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("face.create")?;
    let asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let person_id = body
        .get("personId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let image_width = body.get("imageWidth").and_then(Value::as_i64).unwrap_or(0);
    let image_height = body.get("imageHeight").and_then(Value::as_i64).unwrap_or(0);
    let x = body.get("x").and_then(Value::as_i64).unwrap_or(0);
    let y = body.get("y").and_then(Value::as_i64).unwrap_or(0);
    let width = body.get("width").and_then(Value::as_i64).unwrap_or(0);
    let height = body.get("height").and_then(Value::as_i64).unwrap_or(0);
    asset_owned_by(&state, &auth, asset_id).await?;
    let conn = state.db.connect().await?;
    let mut person_rows = conn
        .query(
            "SELECT personGroupId FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(person_id.to_string()),
            ],
        )
        .await?;
    if person_rows.next().await?.is_none() {
        return Err(ApiError::BadRequest(
            "Not found or no person.read access".to_string(),
        ));
    }
    drop(person_rows);
    let mut asset_rows = conn
        .query(
            "SELECT ownerId, visibility, deletedAt FROM asset WHERE id = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let Some(row) = asset_rows.next().await? else {
        return Err(ApiError::BadRequest("Asset not found".to_string()));
    };
    let owner_id = crate::db::text(&row, 0)?;
    let visibility = crate::db::text(&row, 1)?;
    let deleted_at = crate::db::opt_text(&row, 2)?;
    drop(asset_rows);
    let face_id = uuid::Uuid::new_v4().to_string();
    let now = auth::now_iso();
    conn.execute(
        "INSERT INTO asset_face (id, assetId, personGroupId, imageWidth, imageHeight, boundingBoxX1, boundingBoxY1, boundingBoxX2, boundingBoxY2, sourceType, deletedAt, updatedAt, updateId, isVisible, ownerId, assetVisibility, assetDeletedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'manual', NULL, ?10, ?11, 1, ?12, ?13, ?14)",
        vec![
            turso::Value::Text(face_id.clone()),
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(person_id.to_string()),
            turso::Value::Integer(image_width),
            turso::Value::Integer(image_height),
            turso::Value::Integer(x),
            turso::Value::Integer(y),
            turso::Value::Integer(x + width),
            turso::Value::Integer(y + height),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(owner_id),
            turso::Value::Text(visibility),
            deleted_at.map(turso::Value::Text).unwrap_or(turso::Value::Null),
        ],
    )
    .await?;
    let mut rows = conn
        .query(
            "SELECT faceAssetId FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(person_id.to_string()),
            ],
        )
        .await?;
    let face_asset_id = match rows.next().await? {
        Some(row) => crate::db::opt_text(&row, 0)?,
        None => None,
    };
    drop(rows);
    if face_asset_id.is_none() {
        conn.execute(
            "UPDATE person SET faceAssetId = ?1, updatedAt = ?2, updateId = ?3 WHERE ownerId = ?4 AND personGroupId = ?5",
            vec![
                turso::Value::Text(face_id),
                turso::Value::Text(now),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(person_id.to_string()),
            ],
        )
        .await?;
    }
    Ok(EmptyResponse(StatusCode::CREATED))
}

async fn person_by_id(state: &AppState, owner_id: &str, person_id: &str) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT personGroupId, name, birthDate, thumbnailPath, isHidden, isFavorite, color, updatedAt FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Text(person_id.to_string()),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest("Person not found".to_string()));
    };
    person_json_from_row(&row, 0)
}

pub async fn reassign_face(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(person_group_id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Json<Value>> {
    auth.require_permission("face.update")?;
    let face_id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let _ = person_by_id(&state, &auth.user.id, &person_group_id).await?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT af.personGroupId, a.ownerId FROM asset_face af JOIN asset a ON a.id = af.assetId WHERE af.id = ?1 AND af.deletedAt IS NULL",
            vec![turso::Value::Text(face_id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest(
            "Not found or no face.update access".to_string(),
        ));
    };
    let old_person = crate::db::opt_text(&row, 0)?;
    let owner_id = crate::db::text(&row, 1)?;
    drop(rows);
    if owner_id != auth.user.id {
        return Err(ApiError::BadRequest(
            "Not found or no face.update access".to_string(),
        ));
    }
    let now = auth::now_iso();
    conn.execute(
        "UPDATE asset_face SET personGroupId = ?1, updatedAt = ?2, updateId = ?3 WHERE id = ?4",
        vec![
            turso::Value::Text(person_group_id.clone()),
            turso::Value::Text(now.clone()),
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(face_id.to_string()),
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
                turso::Value::Text(face_id.to_string()),
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(auth.user.id.clone()),
                turso::Value::Text(person_group_id.clone()),
            ],
        )
        .await?;
        crate::jobs::enqueue(
            &state,
            "thumbnailGeneration",
            "PersonGenerateThumbnail",
            json!({ "ownerId": auth.user.id, "personGroupId": person_group_id }),
        )
        .await?;
    }
    if let Some(old_person) = old_person {
        if old_person != person_group_id {
            let mut old_rows = conn
                .query(
                    "SELECT faceAssetId FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
                    vec![
                        turso::Value::Text(auth.user.id.clone()),
                        turso::Value::Text(old_person.clone()),
                    ],
                )
                .await?;
            let old_feature = match old_rows.next().await? {
                Some(row) => crate::db::opt_text(&row, 0)?,
                None => None,
            };
            drop(old_rows);
            if old_feature.as_deref() == Some(face_id) {
                let mut next_rows = conn
                    .query(
                        "SELECT id FROM asset_face WHERE personGroupId = ?1 AND deletedAt IS NULL LIMIT 1",
                        vec![turso::Value::Text(old_person.clone())],
                    )
                    .await?;
                let next_face = match next_rows.next().await? {
                    Some(row) => Some(crate::db::text(&row, 0)?),
                    None => None,
                };
                drop(next_rows);
                conn.execute(
                    "UPDATE person SET faceAssetId = ?1, updatedAt = ?2, updateId = ?3 WHERE ownerId = ?4 AND personGroupId = ?5",
                    vec![
                        next_face
                            .as_ref()
                            .cloned()
                            .map(turso::Value::Text)
                            .unwrap_or(turso::Value::Null),
                        turso::Value::Text(now),
                        turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                        turso::Value::Text(auth.user.id.clone()),
                        turso::Value::Text(old_person.clone()),
                    ],
                )
                .await?;
                if next_face.is_some() {
                    crate::jobs::enqueue(
                        &state,
                        "thumbnailGeneration",
                        "PersonGenerateThumbnail",
                        json!({ "ownerId": auth.user.id, "personGroupId": old_person }),
                    )
                    .await?;
                }
            }
        }
    }
    let person = person_by_id(&state, &auth.user.id, &person_group_id).await?;
    Ok(Json(person))
}

pub async fn delete_face(
    State(state): State<AppState>,
    auth: CurrentAuth,
    Path(face_id): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    auth.require_permission("face.delete")?;
    let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT a.ownerId, af.personGroupId FROM asset_face af JOIN asset a ON a.id = af.assetId WHERE af.id = ?1",
            vec![turso::Value::Text(face_id.clone())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::BadRequest(
            "Not found or no face.delete access".to_string(),
        ));
    };
    let owner_id = crate::db::text(&row, 0)?;
    let person_group_id = crate::db::opt_text(&row, 1)?;
    drop(rows);
    if owner_id != auth.user.id {
        return Err(ApiError::BadRequest(
            "Not found or no face.delete access".to_string(),
        ));
    }
    let now = auth::now_iso();
    if force {
        conn.execute(
            "DELETE FROM asset_face WHERE id = ?1",
            vec![turso::Value::Text(face_id.clone())],
        )
        .await?;
    } else {
        conn.execute(
            "UPDATE asset_face SET deletedAt = ?1, updatedAt = ?1, updateId = ?2 WHERE id = ?3",
            vec![
                turso::Value::Text(now.clone()),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(face_id.clone()),
            ],
        )
        .await?;
    }
    if let Some(person_group_id) = person_group_id {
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
        if feature.as_deref() == Some(face_id.as_str()) {
            let mut next_rows = conn
                .query(
                    "SELECT id FROM asset_face WHERE personGroupId = ?1 AND deletedAt IS NULL LIMIT 1",
                    vec![turso::Value::Text(person_group_id.clone())],
                )
                .await?;
            let next_face = match next_rows.next().await? {
                Some(row) => Some(crate::db::text(&row, 0)?),
                None => None,
            };
            drop(next_rows);
            conn.execute(
                "UPDATE person SET faceAssetId = ?1, updatedAt = ?2, updateId = ?3 WHERE ownerId = ?4 AND personGroupId = ?5",
                vec![
                    next_face
                        .map(|id| turso::Value::Text(id))
                        .unwrap_or(turso::Value::Null),
                    turso::Value::Text(now),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(auth.user.id.clone()),
                    turso::Value::Text(person_group_id),
                ],
            )
            .await?;
        }
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}
