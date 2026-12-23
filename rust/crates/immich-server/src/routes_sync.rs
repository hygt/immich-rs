use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};

use crate::auth::{self, CurrentAuth};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ApiJson, EmptyResponse};
use crate::state::AppState;

const SYNC_TYPES_ORDER: &[&str] = &[
    "PendingResetV1",
    "AuthUsersV1",
    "AuthUsersV2",
    "UsersV1",
    "PartnersV1",
    "AssetsV2",
    "StacksV1",
    "PartnerAssetsV2",
    "PartnerStacksV1",
    "AlbumAssetsV2",
    "AlbumsV2",
    "AlbumsV3",
    "AlbumUsersV1",
    "AlbumToAssetsV1",
    "AssetExifsV1",
    "AlbumAssetExifsV1",
    "AssetOcrV1",
    "PartnerAssetExifsV1",
    "MemoriesV1",
    "MemoriesV2",
    "MemoryToAssetsV1",
    "MemoryToAssetsV2",
    "PeopleV1",
    "AssetFacesV2",
    "AssetFacesV3",
    "UserMetadataV1",
    "AssetMetadataV1",
    "AssetEditsV1",
];

fn session_id(auth: &CurrentAuth) -> ApiResult<String> {
    auth.session_id
        .clone()
        .ok_or_else(|| ApiError::Forbidden("Sync endpoints cannot be used with API keys".to_string()))
}

#[derive(Clone)]
struct Cursor {
    timestamp: String,
    id: String,
}

fn cursor_from_map(map: &std::collections::HashMap<String, String>, typ: &str) -> Option<Cursor> {
    let ack = map.get(typ)?;
    let (_, rest) = ack.split_once('|')?;
    let update_id = rest.split('|').next().unwrap_or("");
    if update_id.is_empty() || update_id == "complete" {
        return None;
    }
    match update_id.split_once(';') {
        Some((timestamp, id)) => Some(Cursor {
            timestamp: timestamp.to_string(),
            id: id.to_string(),
        }),
        None => Some(Cursor {
            timestamp: update_id.to_string(),
            id: String::new(),
        }),
    }
}

fn after_cursor(updated_at: &str, id: &str, cursor: Option<&Cursor>) -> bool {
    let Some(cursor) = cursor else {
        return true;
    };
    let left = auth::parse_iso(updated_at);
    let right = auth::parse_iso(&cursor.timestamp);
    if left > right {
        true
    } else if left < right {
        false
    } else {
        id > cursor.id.as_str()
    }
}

fn line(out: &mut String, typ: &str, data: Value, updated_at: &str, id: &str) {
    let ack = format!("{typ}|{updated_at};{id}");
    let item = json!({ "type": typ, "data": data, "ack": ack });
    out.push_str(&serde_json::to_string(&item).unwrap_or_default());
    out.push('\n');
}

fn opt_thumbhash(value: &turso::Value) -> Value {
    match value {
        turso::Value::Blob(bytes) if !bytes.is_empty() => Value::String(BASE64.encode(bytes)),
        _ => Value::Null,
    }
}

fn checksum_string(value: &turso::Value) -> String {
    match value {
        turso::Value::Blob(bytes) => BASE64.encode(bytes),
        turso::Value::Text(text) => text.clone(),
        _ => String::new(),
    }
}

fn nullable_i64(value: Option<i64>) -> Value {
    value.map(|value| json!(value)).unwrap_or(Value::Null)
}

fn nullable_f64(value: Option<f64>) -> Value {
    value.map(|value| json!(value)).unwrap_or(Value::Null)
}

fn nullable_text(value: Option<String>) -> Value {
    value.map(Value::String).unwrap_or(Value::Null)
}

fn asset_data(row: &turso::Row, is_favorite: bool) -> ApiResult<Value> {
    Ok(json!({
        "id": crate::db::text(row, 0)?,
        "ownerId": crate::db::text(row, 1)?,
        "originalFileName": crate::db::text(row, 2)?,
        "thumbhash": opt_thumbhash(&row.get_value(3)?),
        "checksum": checksum_string(&row.get_value(4)?),
        "fileCreatedAt": crate::db::opt_text(row, 5)?,
        "fileModifiedAt": crate::db::opt_text(row, 6)?,
        "createdAt": crate::db::opt_text(row, 7)?,
        "localDateTime": crate::db::opt_text(row, 8)?,
        "duration": nullable_i64(crate::db::opt_integer(row, 9)?),
        "type": crate::db::text(row, 10)?,
        "deletedAt": crate::db::opt_text(row, 11)?,
        "isFavorite": is_favorite,
        "visibility": crate::db::text(row, 13)?,
        "livePhotoVideoId": crate::db::opt_text(row, 14)?,
        "stackId": crate::db::opt_text(row, 15)?,
        "libraryId": crate::db::opt_text(row, 16)?,
        "width": nullable_i64(crate::db::opt_integer(row, 17)?),
        "height": nullable_i64(crate::db::opt_integer(row, 18)?),
        "isEdited": crate::db::bool_int(row, 19)?,
    }))
}

const ASSET_SYNC_SELECT: &str = "id, ownerId, originalFileName, thumbhash, checksum, fileCreatedAt, fileModifiedAt, createdAt, localDateTime, duration, type, deletedAt, isFavorite, visibility, livePhotoVideoId, stackId, libraryId, width, height, isEdited, updatedAt";

async fn emit_assets(
    state: &AppState,
    out: &mut String,
    typ: &str,
    owner_clause: &str,
    params: Vec<turso::Value>,
    checkpoint: Option<&Cursor>,
    force_not_favorite: bool,
) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let sql = format!(
        "SELECT {ASSET_SYNC_SELECT} FROM asset WHERE {owner_clause} ORDER BY updatedAt ASC, id ASC"
    );
    let mut rows = conn.query(&sql, params).await?;
    while let Some(row) = rows.next().await? {
        let id = crate::db::text(&row, 0)?;
        let updated_at = crate::db::text(&row, 20)?;
        if !after_cursor(&updated_at, &id, checkpoint) {
            continue;
        }
        let favorite = if force_not_favorite {
            false
        } else {
            crate::db::bool_int(&row, 12)?
        };
        let data = asset_data(&row, favorite)?;
        line(out, typ, data, &updated_at, &id);
    }
    Ok(())
}

async fn emit_asset_exifs(
    state: &AppState,
    out: &mut String,
    typ: &str,
    owner_clause: &str,
    params: Vec<turso::Value>,
    checkpoint: Option<&Cursor>,
) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let sql = format!(
        "SELECT e.assetId, e.description, e.exifImageWidth, e.exifImageHeight, e.fileSizeInByte, e.orientation, e.dateTimeOriginal, e.modifyDate, e.timeZone, e.latitude, e.longitude, e.projectionType, e.city, e.state, e.country, e.make, e.model, e.lensModel, e.fNumber, e.focalLength, e.iso, e.exposureTime, e.profileDescription, e.rating, e.fps, e.updatedAt FROM asset_exif e JOIN asset a ON a.id = e.assetId WHERE {owner_clause} ORDER BY e.updatedAt ASC, e.assetId ASC"
    );
    let mut rows = conn.query(&sql, params).await?;
    while let Some(row) = rows.next().await? {
        let asset_id = crate::db::text(&row, 0)?;
        let updated_at = crate::db::text(&row, 25)?;
        if !after_cursor(&updated_at, &asset_id, checkpoint) {
            continue;
        }
        let data = json!({
            "assetId": asset_id,
            "description": crate::db::opt_text(&row, 1)?,
            "exifImageWidth": nullable_i64(crate::db::opt_integer(&row, 2)?),
            "exifImageHeight": nullable_i64(crate::db::opt_integer(&row, 3)?),
            "fileSizeInByte": nullable_i64(crate::db::opt_integer(&row, 4)?),
            "orientation": crate::db::opt_text(&row, 5)?,
            "dateTimeOriginal": crate::db::opt_text(&row, 6)?,
            "modifyDate": crate::db::opt_text(&row, 7)?,
            "timeZone": crate::db::opt_text(&row, 8)?,
            "latitude": nullable_f64(crate::db::opt_real(&row, 9)?),
            "longitude": nullable_f64(crate::db::opt_real(&row, 10)?),
            "projectionType": crate::db::opt_text(&row, 11)?,
            "city": crate::db::opt_text(&row, 12)?,
            "state": crate::db::opt_text(&row, 13)?,
            "country": crate::db::opt_text(&row, 14)?,
            "make": crate::db::opt_text(&row, 15)?,
            "model": crate::db::opt_text(&row, 16)?,
            "lensModel": crate::db::opt_text(&row, 17)?,
            "fNumber": nullable_f64(crate::db::opt_real(&row, 18)?),
            "focalLength": nullable_f64(crate::db::opt_real(&row, 19)?),
            "iso": nullable_i64(crate::db::opt_integer(&row, 20)?),
            "exposureTime": crate::db::opt_text(&row, 21)?,
            "profileDescription": crate::db::opt_text(&row, 22)?,
            "rating": nullable_i64(crate::db::opt_integer(&row, 23)?),
            "fps": nullable_f64(crate::db::opt_real(&row, 24)?),
        });
        line(out, typ, data, &updated_at, &asset_id);
    }
    Ok(())
}

fn entity_type(request_type: &str) -> &str {
    match request_type {
        "AuthUsersV1" => "AuthUserV1",
        "AuthUsersV2" => "AuthUserV2",
        "UsersV1" => "UserV1",
        "PartnersV1" => "PartnerV1",
        "AssetsV2" => "AssetV2",
        "PartnerAssetsV2" => "PartnerAssetV2",
        "AssetExifsV1" => "AssetExifV1",
        "PartnerAssetExifsV1" => "PartnerAssetExifV1",
        "AlbumsV2" => "AlbumV2",
        "AlbumsV3" => "AlbumV3",
        "AlbumUsersV1" => "AlbumUserV1",
        "AlbumToAssetsV1" => "AlbumToAssetV1",
        "AlbumAssetsV2" => "AlbumAssetCreateV2",
        "AlbumAssetExifsV1" => "AlbumAssetExifCreateV1",
        "StacksV1" => "StackV1",
        "PartnerStacksV1" => "PartnerStackV1",
        "PeopleV1" => "PersonV1",
        "AssetFacesV2" => "AssetFaceV2",
        "AssetFacesV3" => "AssetFaceV3",
        other => other,
    }
}

async fn emit_sync(state: &AppState, auth: &CurrentAuth, types: &[String], out: &mut String) -> ApiResult<()> {
    let session = session_id(auth)?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT type, ack FROM session_sync_checkpoint WHERE sessionId = ?1",
            vec![turso::Value::Text(session.clone())],
        )
        .await?;
    let mut checkpoint_map = std::collections::HashMap::new();
    while let Some(row) = rows.next().await? {
        checkpoint_map.insert(
            crate::db::text(&row, 0)?,
            crate::db::text(&row, 1)?,
        );
    }
    drop(rows);
    let now = auth::now_iso();
    let requested = |typ: &str| types.iter().any(|item| item == typ);
    for typ in SYNC_TYPES_ORDER {
        if !requested(typ) {
            continue;
        }
        let entity = entity_type(typ);
        let checkpoint = cursor_from_map(&checkpoint_map, entity);
        match *typ {
            "AuthUsersV1" | "AuthUsersV2" => {
                let mut rows = conn
                    .query(
                        "SELECT id, name, email, avatarColor, deletedAt, profileImagePath, profileChangedAt, isAdmin, pinCode, oauthId, storageLabel, quotaSizeInBytes, quotaUsageInBytes, updatedAt FROM user WHERE id = ?1",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                if let Some(row) = rows.next().await? {
                    let id = crate::db::text(&row, 0)?;
                    let updated_at = crate::db::text(&row, 13)?;
                    if after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        let profile_path = crate::db::text(&row, 5)?;
                        let oauth_id = crate::db::opt_text(&row, 9)?;
                        let data = json!({
                            "id": id,
                            "name": crate::db::text(&row, 1)?,
                            "email": crate::db::text(&row, 2)?,
                            "avatarColor": crate::db::opt_text(&row, 3)?,
                            "deletedAt": crate::db::opt_text(&row, 4)?,
                            "hasProfileImage": !profile_path.is_empty(),
                            "profileChangedAt": crate::db::text(&row, 6)?,
                            "isAdmin": crate::db::bool_int(&row, 7)?,
                            "pinCode": crate::db::opt_text(&row, 8)?,
                            "oauthId": if *typ == "AuthUsersV1" { Value::String(oauth_id.unwrap_or_default()) } else { nullable_text(oauth_id) },
                            "storageLabel": crate::db::opt_text(&row, 10)?,
                            "quotaSizeInBytes": nullable_i64(crate::db::opt_integer(&row, 11)?),
                            "quotaUsageInBytes": crate::db::integer(&row, 12)?,
                        });
                        line(out, entity, data, &updated_at, &id);
                    }
                }
            }
            "UsersV1" => {
                let mut rows = conn
                    .query(
                        "SELECT id, name, email, avatarColor, deletedAt, profileImagePath, profileChangedAt, updatedAt FROM user ORDER BY updatedAt ASC, id ASC",
                        (),
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let id = crate::db::text(&row, 0)?;
                    let updated_at = crate::db::text(&row, 7)?;
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let profile_path = crate::db::text(&row, 5)?;
                    let data = json!({
                        "id": id,
                        "name": crate::db::text(&row, 1)?,
                        "email": crate::db::text(&row, 2)?,
                        "avatarColor": crate::db::opt_text(&row, 3)?,
                        "deletedAt": crate::db::opt_text(&row, 4)?,
                        "hasProfileImage": !profile_path.is_empty(),
                        "profileChangedAt": crate::db::text(&row, 6)?,
                    });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "PartnersV1" => {
                let mut rows = conn
                    .query(
                        "SELECT sharedById, sharedWithId, inTimeline, updatedAt FROM partner WHERE sharedById = ?1 OR sharedWithId = ?1 ORDER BY updatedAt ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let shared_by = crate::db::text(&row, 0)?;
                    let shared_with = crate::db::text(&row, 1)?;
                    let updated_at = crate::db::text(&row, 3)?;
                    let id = format!("{shared_by}:{shared_with}");
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let data = json!({
                        "sharedById": shared_by,
                        "sharedWithId": shared_with,
                        "inTimeline": crate::db::bool_int(&row, 2)?,
                    });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "AssetsV2" => {
                emit_assets(
                    state,
                    out,
                    entity,
                    "ownerId = ?1",
                    vec![turso::Value::Text(auth.user.id.clone())],
                    checkpoint.as_ref(),
                    false,
                )
                .await?;
            }
            "PartnerAssetsV2" => {
                emit_assets(
                    state,
                    out,
                    entity,
                    "ownerId IN (SELECT sharedById FROM partner WHERE sharedWithId = ?1)",
                    vec![turso::Value::Text(auth.user.id.clone())],
                    checkpoint.as_ref(),
                    true,
                )
                .await?;
            }
            "AssetExifsV1" => {
                emit_asset_exifs(
                    state,
                    out,
                    entity,
                    "a.ownerId = ?1",
                    vec![turso::Value::Text(auth.user.id.clone())],
                    checkpoint.as_ref(),
                )
                .await?;
            }
            "PartnerAssetExifsV1" => {
                emit_asset_exifs(
                    state,
                    out,
                    entity,
                    "a.ownerId IN (SELECT sharedById FROM partner WHERE sharedWithId = ?1)",
                    vec![turso::Value::Text(auth.user.id.clone())],
                    checkpoint.as_ref(),
                )
                .await?;
            }
            "AlbumsV2" | "AlbumsV3" => {
                let mut rows = conn
                    .query(
                        "SELECT a.id, a.albumName, a.description, a.createdAt, a.updatedAt, a.albumThumbnailAssetId, a.isActivityEnabled, a.isPinned, a.\"order\" FROM album a JOIN album_user au ON au.albumId = a.id AND au.userId = ?1 WHERE a.deletedAt IS NULL ORDER BY a.updatedAt ASC, a.id ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let id = crate::db::text(&row, 0)?;
                    let updated_at = crate::db::text(&row, 4)?;
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let mut data = json!({
                        "id": id,
                        "name": crate::db::text(&row, 1)?,
                        "description": crate::db::text(&row, 2)?,
                        "createdAt": crate::db::text(&row, 3)?,
                        "updatedAt": updated_at,
                        "thumbnailAssetId": crate::db::opt_text(&row, 5)?,
                        "isActivityEnabled": crate::db::bool_int(&row, 6)?,
                        "order": crate::db::text(&row, 8)?,
                    });
                    if *typ == "AlbumsV3" {
                        if let Some(object) = data.as_object_mut() {
                            object.insert("isPinned".to_string(), json!(crate::db::bool_int(&row, 7)?));
                        }
                    }
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "AlbumUsersV1" => {
                let mut rows = conn
                    .query(
                        "SELECT au.albumId, au.userId, au.role, au.updatedAt FROM album_user au WHERE au.albumId IN (SELECT albumId FROM album_user WHERE userId = ?1) ORDER BY au.updatedAt ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let album_id = crate::db::text(&row, 0)?;
                    let user_id = crate::db::text(&row, 1)?;
                    let updated_at = crate::db::text(&row, 3)?;
                    let id = format!("{album_id}:{user_id}");
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let data = json!({
                        "albumId": album_id,
                        "userId": user_id,
                        "role": crate::db::text(&row, 2)?,
                    });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "AlbumToAssetsV1" | "AlbumAssetsV2" => {
                let mut rows = conn
                    .query(
                        "SELECT aa.albumId, aa.assetId, aa.updatedAt FROM album_asset aa WHERE aa.albumId IN (SELECT albumId FROM album_user WHERE userId = ?1) ORDER BY aa.updatedAt ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                let mut pairs = Vec::new();
                while let Some(row) = rows.next().await? {
                    pairs.push((
                        crate::db::text(&row, 0)?,
                        crate::db::text(&row, 1)?,
                        crate::db::text(&row, 2)?,
                    ));
                }
                drop(rows);
                for (album_id, asset_id, updated_at) in pairs {
                    let id = format!("{album_id}:{asset_id}");
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    if *typ == "AlbumAssetsV2" {
                        let mut asset_rows = conn
                            .query(
                                &format!("SELECT {ASSET_SYNC_SELECT} FROM asset WHERE id = ?1"),
                                vec![turso::Value::Text(asset_id.clone())],
                            )
                            .await?;
                        if let Some(asset_row) = asset_rows.next().await? {
                            let data = asset_data(&asset_row, false)?;
                            line(out, "AlbumAssetCreateV2", data, &updated_at, &id);
                        }
                    } else {
                        let data = json!({ "albumId": album_id, "assetId": asset_id });
                        line(out, entity, data, &updated_at, &id);
                    }
                }
            }
            "AlbumAssetExifsV1" => {
                let mut rows = conn
                    .query(
                        "SELECT aa.albumId, aa.assetId, aa.updatedAt FROM album_asset aa WHERE aa.albumId IN (SELECT albumId FROM album_user WHERE userId = ?1) ORDER BY aa.updatedAt ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                let mut pairs = Vec::new();
                while let Some(row) = rows.next().await? {
                    pairs.push((
                        crate::db::text(&row, 0)?,
                        crate::db::text(&row, 1)?,
                        crate::db::text(&row, 2)?,
                    ));
                }
                drop(rows);
                for (album_id, asset_id, updated_at) in pairs {
                    let id = format!("{album_id}:{asset_id}");
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let mut exif_rows = conn
                        .query(
                            "SELECT e.assetId, e.description, e.city, e.country, e.dateTimeOriginal FROM asset_exif e WHERE e.assetId = ?1",
                            vec![turso::Value::Text(asset_id.clone())],
                        )
                        .await?;
                    if let Some(row) = exif_rows.next().await? {
                        let data = json!({
                            "assetId": asset_id,
                            "description": crate::db::opt_text(&row, 1)?,
                            "city": crate::db::opt_text(&row, 2)?,
                            "country": crate::db::opt_text(&row, 3)?,
                            "dateTimeOriginal": crate::db::opt_text(&row, 4)?,
                        });
                        line(out, entity, data, &updated_at, &id);
                    }
                }
            }
            "StacksV1" => {
                let mut rows = conn
                    .query(
                        "SELECT id, createdAt, updatedAt, primaryAssetId, ownerId FROM stack WHERE ownerId = ?1 ORDER BY updatedAt ASC, id ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let id = crate::db::text(&row, 0)?;
                    let updated_at = crate::db::text(&row, 2)?;
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let data = json!({
                        "id": id,
                        "createdAt": crate::db::text(&row, 1)?,
                        "updatedAt": updated_at,
                        "primaryAssetId": crate::db::text(&row, 3)?,
                        "ownerId": crate::db::text(&row, 4)?,
                    });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "PartnerStacksV1" => {
                let mut rows = conn
                    .query(
                        "SELECT id, createdAt, updatedAt, primaryAssetId, ownerId FROM stack WHERE ownerId IN (SELECT sharedById FROM partner WHERE sharedWithId = ?1) ORDER BY updatedAt ASC, id ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let id = crate::db::text(&row, 0)?;
                    let updated_at = crate::db::text(&row, 2)?;
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let data = json!({
                        "id": id,
                        "createdAt": crate::db::text(&row, 1)?,
                        "updatedAt": updated_at,
                        "primaryAssetId": crate::db::text(&row, 3)?,
                        "ownerId": crate::db::text(&row, 4)?,
                    });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "PeopleV1" => {
                let mut rows = conn
                    .query(
                        "SELECT personGroupId, createdAt, updatedAt, ownerId, name, birthDate, isHidden, isFavorite, color, faceAssetId FROM person WHERE ownerId = ?1 ORDER BY updatedAt ASC, personGroupId ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let id = crate::db::text(&row, 0)?;
                    let updated_at = crate::db::text(&row, 2)?;
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let data = json!({
                        "id": id,
                        "createdAt": crate::db::text(&row, 1)?,
                        "updatedAt": updated_at,
                        "ownerId": crate::db::text(&row, 3)?,
                        "name": crate::db::text(&row, 4)?,
                        "birthDate": crate::db::opt_text(&row, 5)?,
                        "isHidden": crate::db::bool_int(&row, 6)?,
                        "isFavorite": crate::db::bool_int(&row, 7)?,
                        "color": crate::db::opt_text(&row, 8)?,
                        "faceAssetId": crate::db::opt_text(&row, 9)?,
                    });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "AssetFacesV2" | "AssetFacesV3" => {
                let owner_filter = if *typ == "AssetFacesV3" {
                    "a.ownerId IN (SELECT id FROM user WHERE clusterGroupId = (SELECT clusterGroupId FROM user WHERE id = ?1))"
                } else {
                    "a.ownerId = ?1"
                };
                let mut rows = conn
                    .query(
                        &format!(
                            "SELECT af.id, af.assetId, af.personGroupId, af.imageWidth, af.imageHeight, af.boundingBoxX1, af.boundingBoxY1, af.boundingBoxX2, af.boundingBoxY2, af.sourceType, af.isVisible, af.deletedAt, af.updatedAt FROM asset_face af JOIN asset a ON a.id = af.assetId WHERE {owner_filter} ORDER BY af.updatedAt ASC, af.id ASC"
                        ),
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let id = crate::db::text(&row, 0)?;
                    let updated_at = crate::db::text(&row, 12)?;
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let data = json!({
                        "id": id,
                        "assetId": crate::db::text(&row, 1)?,
                        "personId": crate::db::opt_text(&row, 2)?,
                        "imageWidth": crate::db::integer(&row, 3)?,
                        "imageHeight": crate::db::integer(&row, 4)?,
                        "boundingBoxX1": crate::db::integer(&row, 5)?,
                        "boundingBoxY1": crate::db::integer(&row, 6)?,
                        "boundingBoxX2": crate::db::integer(&row, 7)?,
                        "boundingBoxY2": crate::db::integer(&row, 8)?,
                        "sourceType": crate::db::text(&row, 9)?,
                        "isVisible": crate::db::bool_int(&row, 10)?,
                        "deletedAt": crate::db::opt_text(&row, 11)?,
                    });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "UserMetadataV1" => {
                let mut rows = conn
                    .query(
                        "SELECT userId, key, value, updatedAt FROM user_metadata WHERE userId = ?1 ORDER BY updatedAt ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let user_id = crate::db::text(&row, 0)?;
                    let key = crate::db::text(&row, 1)?;
                    let updated_at = crate::db::text(&row, 3)?;
                    let id = format!("{user_id}:{key}");
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let value = serde_json::from_str(&crate::db::text(&row, 2)?).unwrap_or(Value::Null);
                    let data = json!({ "userId": user_id, "key": key, "value": value });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            "AssetMetadataV1" => {
                let mut rows = conn
                    .query(
                        "SELECT am.assetId, am.key, am.value, am.updatedAt FROM asset_metadata am JOIN asset a ON a.id = am.assetId WHERE a.ownerId = ?1 ORDER BY am.updatedAt ASC",
                        vec![turso::Value::Text(auth.user.id.clone())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let asset_id = crate::db::text(&row, 0)?;
                    let key = crate::db::text(&row, 1)?;
                    let updated_at = crate::db::text(&row, 3)?;
                    let id = format!("{asset_id}:{key}");
                    if !after_cursor(&updated_at, &id, checkpoint.as_ref()) {
                        continue;
                    }
                    let value = serde_json::from_str(&crate::db::text(&row, 2)?).unwrap_or(Value::Null);
                    let data = json!({ "assetId": asset_id, "key": key, "value": value });
                    line(out, entity, data, &updated_at, &id);
                }
            }
            _ => {}
        }
    }
    out.push_str(
        &serde_json::to_string(&json!({
            "type": "SyncCompleteV1",
            "data": {},
            "ack": format!("SyncCompleteV1|{now}"),
        }))
        .unwrap_or_default(),
    );
    out.push('\n');
    Ok(())
}

pub async fn get_sync_ack(
    State(state): State<AppState>,
    auth: CurrentAuth,
) -> ApiResult<Json<Value>> {
    let session = session_id(&auth)?;
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT type, ack FROM session_sync_checkpoint WHERE sessionId = ?1 ORDER BY type ASC",
            vec![turso::Value::Text(session)],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(json!({
            "type": crate::db::text(&row, 0)?,
            "ack": crate::db::text(&row, 1)?,
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn set_sync_ack(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    let session = session_id(&auth)?;
    let acks = body
        .get("acks")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?;
    let conn = state.db.connect().await?;
    for ack in acks {
        let Some(ack) = ack.as_str() else {
            continue;
        };
        let parts = ack.split('|').collect::<Vec<_>>();
        let typ = parts.first().copied().unwrap_or("");
        if typ == "SyncResetV1" {
            conn.execute(
                "DELETE FROM session_sync_checkpoint WHERE sessionId = ?1",
                vec![turso::Value::Text(session.clone())],
            )
            .await?;
            return Ok(EmptyResponse(StatusCode::NO_CONTENT));
        }
        if typ == "SyncPendingResetV1" {
            continue;
        }
        if typ.is_empty() {
            return Err(ApiError::BadRequest(format!("Invalid ack type: {typ}")));
        }
        let now = auth::now_iso();
        conn.execute(
            "INSERT INTO session_sync_checkpoint (sessionId, type, ack, createdAt, updatedAt, updateId) VALUES (?1, ?2, ?3, ?4, ?4, ?5) ON CONFLICT(sessionId, type) DO UPDATE SET ack = excluded.ack, updatedAt = excluded.updatedAt",
            vec![
                turso::Value::Text(session.clone()),
                turso::Value::Text(typ.to_string()),
                turso::Value::Text(ack.to_string()),
                turso::Value::Text(now),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            ],
        )
        .await?;
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn delete_sync_ack(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<EmptyResponse> {
    let session = session_id(&auth)?;
    let conn = state.db.connect().await?;
    let types = body
        .get("types")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if types.is_empty() {
        conn.execute(
            "DELETE FROM session_sync_checkpoint WHERE sessionId = ?1",
            vec![turso::Value::Text(session)],
        )
        .await?;
    } else {
        for typ in types {
            if let Some(typ) = typ.as_str() {
                conn.execute(
                    "DELETE FROM session_sync_checkpoint WHERE sessionId = ?1 AND type = ?2",
                    vec![
                        turso::Value::Text(session.clone()),
                        turso::Value::Text(typ.to_string()),
                    ],
                )
                .await?;
            }
        }
    }
    Ok(EmptyResponse(StatusCode::NO_CONTENT))
}

pub async fn sync_stream(
    State(state): State<AppState>,
    auth: CurrentAuth,
    ApiJson(body): ApiJson<Value>,
) -> ApiResult<Response> {
    let session = session_id(&auth)?;
    let types = body
        .get("types")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::BadRequest("Validation failed".to_string()))?
        .iter()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let reset = body.get("reset").and_then(Value::as_bool).unwrap_or(false);
    let conn = state.db.connect().await?;
    if reset {
        conn.execute(
            "DELETE FROM session_sync_checkpoint WHERE sessionId = ?1",
            vec![turso::Value::Text(session.clone())],
        )
        .await?;
    }
    let mut out = String::new();
    emit_sync(&state, &auth, &types, &mut out).await?;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/jsonlines+json")
        .body(Body::from(out))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(response)
}
