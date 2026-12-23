use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::auth::{self, CurrentAuth};
use crate::db::{bool_int, integer, opt_integer, opt_real, opt_text, text};
use crate::error::{ApiError, ApiResult};
use crate::routes_assets::AssetRow;
use crate::state::AppState;

#[derive(Clone)]
pub struct SearchCandidate {
    pub asset: AssetRow,
    pub make: Option<String>,
    pub model: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub rating: Option<i64>,
    pub description: Option<String>,
    pub lens_model: Option<String>,
    pub file_size: Option<i64>,
}

pub async fn search_user_ids(
    state: &AppState,
    auth: &CurrentAuth,
    visibility: Option<&str>,
) -> ApiResult<Vec<String>> {
    if visibility == Some("locked") {
        return Ok(vec![auth.user.id.clone()]);
    }
    let mut ids = vec![auth.user.id.clone()];
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT sharedById FROM partner WHERE sharedWithId = ?1 AND inTimeline = 1",
            vec![turso::Value::Text(auth.user.id.clone())],
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let id = text(&row, 0)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(ids)
}

const CANDIDATE_COLUMNS: &str = "a.id, a.ownerId, a.type, a.originalPath, a.fileCreatedAt, a.fileModifiedAt, a.isFavorite, a.duration, a.checksum, a.livePhotoVideoId, a.updatedAt, a.createdAt, a.originalFileName, a.thumbhash, a.isOffline, a.libraryId, a.isExternal, a.deletedAt, a.localDateTime, a.stackId, a.duplicateId, a.status, a.updateId, a.visibility, a.width, a.height, a.isEdited, e.make, e.model, e.city, e.state, e.country, e.latitude, e.longitude, e.rating, e.description, e.lensModel, e.fileSizeInByte";

fn candidate_from_row(row: &turso::Row) -> ApiResult<SearchCandidate> {
    let asset = AssetRow::from_row(row)?;
    Ok(SearchCandidate {
        asset,
        make: opt_text(row, 27)?,
        model: opt_text(row, 28)?,
        city: opt_text(row, 29)?,
        state: opt_text(row, 30)?,
        country: opt_text(row, 31)?,
        latitude: opt_real(row, 32)?,
        longitude: opt_real(row, 33)?,
        rating: opt_integer(row, 34)?,
        description: opt_text(row, 35)?,
        lens_model: opt_text(row, 36)?,
        file_size: opt_integer(row, 37)?,
    })
}

pub async fn load_candidates(
    state: &AppState,
    owner_ids: &[String],
    with_embedding: bool,
) -> ApiResult<Vec<(SearchCandidate, Option<Vec<f32>>)>> {
    load_candidates_filtered(state, owner_ids, with_embedding, None).await
}

pub async fn load_candidates_filtered(
    state: &AppState,
    owner_ids: &[String],
    with_embedding: bool,
    filter_ids: Option<&HashSet<String>>,
) -> ApiResult<Vec<(SearchCandidate, Option<Vec<f32>>)>> {
    if owner_ids.is_empty() {
        return Ok(Vec::new());
    }
    if filter_ids.is_some_and(|ids| ids.is_empty()) {
        return Ok(Vec::new());
    }
    let conn = state.db.connect().await?;
    let mut params = owner_ids
        .iter()
        .map(|id| turso::Value::Text(id.clone()))
        .collect::<Vec<_>>();
    let placeholders = (0..owner_ids.len())
        .map(|index| format!("?{}", index + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let mut filter_sql = String::new();
    if let Some(ids) = filter_ids {
        if ids.len() <= 800 && !ids.is_empty() {
            let list = ids.iter().collect::<Vec<_>>();
            let mut placeholders = Vec::new();
            for id in list {
                params.push(turso::Value::Text(id.clone()));
                placeholders.push(format!("?{}", params.len()));
            }
            filter_sql = format!(" AND a.id IN ({})", placeholders.join(", "));
        }
    }
    let embedding_select = if with_embedding { ", s.embedding" } else { "" };
    let embedding_join = if with_embedding {
        " JOIN smart_search s ON s.assetId = a.id"
    } else {
        ""
    };
    let sql = format!(
        "SELECT {CANDIDATE_COLUMNS}{embedding_select} FROM asset a LEFT JOIN asset_exif e ON e.assetId = a.id{embedding_join} WHERE a.ownerId IN ({placeholders}){filter_sql} ORDER BY a.createdAt ASC, a.id ASC"
    );
    let mut rows = conn.query(&sql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let candidate = candidate_from_row(&row)?;
        let embedding = if with_embedding {
            match row.get_value(38)? {
                turso::Value::Blob(bytes) => Some(crate::ml::blob_to_embedding(&bytes)),
                _ => None,
            }
        } else {
            None
        };
        out.push((candidate, embedding));
    }
    Ok(out)
}

pub async fn load_candidates_by_ids(
    state: &AppState,
    ids: &[String],
) -> ApiResult<HashMap<String, SearchCandidate>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let conn = state.db.connect().await?;
    for chunk in ids.chunks(400) {
        let placeholders = (0..chunk.len())
            .map(|index| format!("?{}", index + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT {CANDIDATE_COLUMNS} FROM asset a LEFT JOIN asset_exif e ON e.assetId = a.id WHERE a.id IN ({placeholders})"
        );
        let params = chunk
            .iter()
            .map(|id| turso::Value::Text(id.clone()))
            .collect::<Vec<_>>();
        let mut rows = conn.query(&sql, params).await?;
        while let Some(row) = rows.next().await? {
            let candidate = candidate_from_row(&row)?;
            out.insert(candidate.asset.id.clone(), candidate);
        }
    }
    Ok(out)
}

pub fn normalize_for_search(value: &str) -> String {
    value
        .chars()
        .flat_map(|character| character.to_lowercase())
        .map(|character| match character {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
            'è' | 'é' | 'ê' | 'ë' | 'ē' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => 'o',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            'ý' | 'ÿ' => 'y',
            'ž' => 'z',
            'š' => 's',
            'č' => 'c',
            'ć' => 'c',
            'ł' => 'l',
            other => other,
        })
        .collect()
}

fn like_match(actual: &str, pattern: &str) -> bool {
    let actual = normalize_for_search(actual).chars().collect::<Vec<_>>();
    let pattern = normalize_for_search(pattern).chars().collect::<Vec<_>>();
    let mut dp = vec![vec![false; actual.len() + 1]; pattern.len() + 1];
    dp[0][0] = true;
    for i in 1..=pattern.len() {
        if pattern[i - 1] == '%' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=pattern.len() {
        for j in 1..=actual.len() {
            dp[i][j] = match pattern[i - 1] {
                '%' => dp[i - 1][j] || dp[i][j - 1],
                '_' => dp[i - 1][j - 1],
                character => dp[i - 1][j - 1] && character == actual[j - 1],
            };
        }
    }
    dp[pattern.len()][actual.len()]
}

fn wildcard_pattern(value: &str) -> String {
    let mut out = String::new();
    for character in value.chars() {
        match character {
            '%' | '_' => out.push(character),
            other => out.push(other),
        }
    }
    out
}

fn nullable_string_matches(
    actual: Option<&str>,
    filter: &Value,
    case_insensitive: bool,
    pattern: bool,
) -> bool {
    let Some(object) = filter.as_object() else {
        return true;
    };
    for (operator, expected) in object {
        let matched = match operator.as_str() {
            "eq" => match expected {
                Value::Null => actual.is_none(),
                Value::String(value) => match actual {
                    Some(actual) => {
                        if case_insensitive {
                            normalize_for_search(actual) == normalize_for_search(value)
                        } else {
                            actual == value
                        }
                    }
                    None => false,
                },
                _ => false,
            },
            "ne" => match expected {
                Value::Null => actual.is_some(),
                Value::String(value) => match actual {
                    Some(actual) => {
                        if case_insensitive {
                            normalize_for_search(actual) != normalize_for_search(value)
                        } else {
                            actual != value
                        }
                    }
                    None => true,
                },
                _ => false,
            },
            "in" => expected
                .as_array()
                .map(|items| {
                    items.iter().any(|item| match item {
                        Value::Null => actual.is_none(),
                        Value::String(value) => actual
                            .map(|actual| {
                                if case_insensitive {
                                    normalize_for_search(actual) == normalize_for_search(value)
                                } else {
                                    actual == value
                                }
                            })
                            .unwrap_or(false),
                        _ => false,
                    })
                })
                .unwrap_or(false),
            "notIn" => expected
                .as_array()
                .map(|items| {
                    !items.iter().any(|item| match item {
                        Value::Null => actual.is_none(),
                        Value::String(value) => actual
                            .map(|actual| {
                                if case_insensitive {
                                    normalize_for_search(actual) == normalize_for_search(value)
                                } else {
                                    actual == value
                                }
                            })
                            .unwrap_or(false),
                        _ => false,
                    })
                })
                .unwrap_or(false),
            "like" | "notLike" => {
                let pattern_value = expected.as_str().unwrap_or("");
                let matched = actual
                    .map(|actual| like_match(actual, &wildcard_pattern(pattern_value)))
                    .unwrap_or(false);
                if operator == "like" {
                    matched
                } else {
                    !matched
                }
            }
            "startsWith" => actual
                .map(|actual| {
                    normalize_for_search(actual).starts_with(&normalize_for_search(expected.as_str().unwrap_or("")))
                })
                .unwrap_or(false),
            "endsWith" => actual
                .map(|actual| {
                    normalize_for_search(actual).ends_with(&normalize_for_search(expected.as_str().unwrap_or("")))
                })
                .unwrap_or(false),
            _ => {
                let _ = pattern;
                true
            }
        };
        if !matched {
            return false;
        }
    }
    true
}

fn number_matches(actual: Option<f64>, filter: &Value) -> bool {
    let Some(object) = filter.as_object() else {
        return true;
    };
    for (operator, expected) in object {
        let matched = if expected.is_null() {
            match operator.as_str() {
                "eq" => actual.is_none(),
                "ne" => actual.is_some(),
                _ => false,
            }
        } else {
            let Some(actual) = actual else {
                let matched = operator == "ne";
                if !matched {
                    return false;
                }
                continue;
            };
            match operator.as_str() {
                "eq" => expected.as_f64().map(|value| (actual - value).abs() < f64::EPSILON).unwrap_or(false),
                "ne" => expected.as_f64().map(|value| (actual - value).abs() >= f64::EPSILON).unwrap_or(false),
                "lt" => expected.as_f64().map(|value| actual < value).unwrap_or(false),
                "lte" => expected.as_f64().map(|value| actual <= value).unwrap_or(false),
                "gt" => expected.as_f64().map(|value| actual > value).unwrap_or(false),
                "gte" => expected.as_f64().map(|value| actual >= value).unwrap_or(false),
                "in" => expected
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_f64)
                            .any(|value| (actual - value).abs() < f64::EPSILON)
                    })
                    .unwrap_or(false),
                "notIn" => expected
                    .as_array()
                    .map(|items| {
                        !items
                            .iter()
                            .filter_map(Value::as_f64)
                            .any(|value| (actual - value).abs() < f64::EPSILON)
                    })
                    .unwrap_or(false),
                _ => true,
            }
        };
        if !matched {
            return false;
        }
    }
    true
}

fn date_value_matches(actual: Option<&str>, expected: &Value) -> bool {
    match expected {
        Value::Null => actual.is_none(),
        Value::String(expected) => actual
            .map(|actual| auth::parse_iso(actual) == auth::parse_iso(expected))
            .unwrap_or(false),
        _ => false,
    }
}

fn date_matches(actual: Option<&str>, filter: &Value) -> bool {
    let Some(object) = filter.as_object() else {
        return true;
    };
    for (operator, expected) in object {
        let matched = match operator.as_str() {
            "eq" => date_value_matches(actual, expected),
            "ne" => !date_value_matches(actual, expected),
            "lt" | "lte" | "gt" | "gte" => {
                let Some(expected) = expected.as_str() else {
                    return false;
                };
                let Some(actual) = actual else {
                    return false;
                };
                let left = auth::parse_iso(actual);
                let right = auth::parse_iso(expected);
                match operator.as_str() {
                    "lt" => left < right,
                    "lte" => left <= right,
                    "gt" => left > right,
                    "gte" => left >= right,
                    _ => true,
                }
            }
            _ => true,
        };
        if !matched {
            return false;
        }
    }
    true
}

fn enum_matches(actual: &str, filter: &Value) -> bool {
    let Some(object) = filter.as_object() else {
        return true;
    };
    for (operator, expected) in object {
        let matched = match operator.as_str() {
            "eq" => expected.as_str() == Some(actual),
            "ne" => expected.as_str() != Some(actual),
            "in" => expected
                .as_array()
                .map(|items| items.iter().any(|item| item.as_str() == Some(actual)))
                .unwrap_or(false),
            "notIn" => expected
                .as_array()
                .map(|items| !items.iter().any(|item| item.as_str() == Some(actual)))
                .unwrap_or(false),
            _ => true,
        };
        if !matched {
            return false;
        }
    }
    true
}

fn bool_matches(actual: bool, filter: &Value) -> bool {
    let Some(object) = filter.as_object() else {
        return true;
    };
    if let Some(expected) = object.get("eq").and_then(Value::as_bool) {
        return actual == expected;
    }
    true
}

fn ids_matches(actual: &HashSet<String>, filter: &Value) -> bool {
    let Some(object) = filter.as_object() else {
        return true;
    };
    if let Some(items) = object.get("any").and_then(Value::as_array) {
        if !items
            .iter()
            .filter_map(Value::as_str)
            .any(|id| actual.contains(id))
        {
            return false;
        }
    }
    if let Some(items) = object.get("all").and_then(Value::as_array) {
        let expected = items
            .iter()
            .filter_map(Value::as_str)
            .collect::<HashSet<_>>();
        if !expected.iter().all(|id| actual.contains(*id)) {
            return false;
        }
    }
    if let Some(items) = object.get("none").and_then(Value::as_array) {
        if items
            .iter()
            .filter_map(Value::as_str)
            .any(|id| actual.contains(id))
        {
            return false;
        }
    }
    true
}

async fn asset_albums(state: &AppState, asset_id: &str) -> ApiResult<HashSet<String>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT albumId FROM album_asset WHERE assetId = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let mut out = HashSet::new();
    while let Some(row) = rows.next().await? {
        out.insert(text(&row, 0)?);
    }
    Ok(out)
}

async fn asset_people(state: &AppState, asset_id: &str) -> ApiResult<HashSet<String>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT DISTINCT personGroupId FROM asset_face WHERE assetId = ?1 AND deletedAt IS NULL AND isVisible = 1 AND personGroupId IS NOT NULL",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let mut out = HashSet::new();
    while let Some(row) = rows.next().await? {
        out.insert(text(&row, 0)?);
    }
    Ok(out)
}

async fn asset_tags(state: &AppState, asset_id: &str) -> ApiResult<HashSet<String>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT tagId FROM tag_asset WHERE assetId = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let mut out = HashSet::new();
    while let Some(row) = rows.next().await? {
        out.insert(text(&row, 0)?);
    }
    let mut rows = conn
        .query(
            "SELECT tc.id_ancestor FROM tag_asset ta JOIN tag_closure tc ON tc.id_descendant = ta.tagId WHERE ta.assetId = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    while let Some(row) = rows.next().await? {
        out.insert(text(&row, 0)?);
    }
    Ok(out)
}

async fn asset_has_encoded_video(state: &AppState, asset_id: &str) -> ApiResult<bool> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT 1 FROM asset_file WHERE assetId = ?1 AND type = 'encoded_video' LIMIT 1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    Ok(rows.next().await?.is_some())
}

fn checksum_equal(actual: &[u8], expected: &str) -> bool {
    if expected.len() == 40 && expected.chars().all(|character| character.is_ascii_hexdigit()) {
        if let Ok(bytes) = hex::decode(expected) {
            return bytes == actual;
        }
    }
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(expected)
        .map(|bytes| bytes == actual)
        .unwrap_or(false)
}

async fn matches_legacy_fields(
    state: &AppState,
    candidate: &SearchCandidate,
    body: &Value,
) -> ApiResult<bool> {
    let asset = &candidate.asset;
    if let Some(value) = body.get("id").and_then(Value::as_str) {
        if asset.id != value {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("libraryId") {
        if value.is_null() {
            if asset.library_id.is_some() {
                return Ok(false);
            }
        } else if let Some(value) = value.as_str() {
            if asset.library_id.as_deref() != Some(value) {
                return Ok(false);
            }
        }
    }
    if let Some(value) = body.get("type").and_then(Value::as_str) {
        if asset.asset_type != value {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("visibility").and_then(Value::as_str) {
        if value == "not-locked" {
            if asset.visibility == "locked" {
                return Ok(false);
            }
        } else if asset.visibility != value {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("isFavorite").and_then(Value::as_bool) {
        if asset.is_favorite != value {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("isOffline").and_then(Value::as_bool) {
        if asset.is_offline != value {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("isMotion").and_then(Value::as_bool) {
        if asset.live_photo_video_id.is_some() != value {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("isEncoded").and_then(Value::as_bool) {
        if asset_has_encoded_video(state, &asset.id).await? != value {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("isNotInAlbum").and_then(Value::as_bool) {
        if value {
            let albums = asset_albums(state, &asset.id).await?;
            if !albums.is_empty() {
                return Ok(false);
            }
        }
    }
    if let Some(value) = body.get("withStacked").and_then(Value::as_bool) {
        if !value && asset.stack_id.is_some() {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("checksum").and_then(Value::as_str) {
        if !checksum_equal(&asset.checksum, value) {
            return Ok(false);
        }
    }
    for (field, operator) in [
        ("createdBefore", "lte"),
        ("createdAfter", "gte"),
        ("updatedBefore", "lte"),
        ("updatedAfter", "gte"),
        ("takenBefore", "lte"),
        ("takenAfter", "gte"),
        ("trashedBefore", "lte"),
        ("trashedAfter", "gte"),
    ] {
        if let Some(value) = body.get(field).and_then(Value::as_str) {
            let actual = match field.split("Before").next().unwrap_or(field) {
                "created" => Some(asset.created_at.as_str()),
                "updated" => Some(asset.updated_at.as_str()),
                "taken" => Some(asset.file_created_at.as_str()),
                "trashed" => asset.deleted_at.as_deref(),
                _ => Some(asset.created_at.as_str()),
            };
            let Some(actual) = actual else {
                return Ok(false);
            };
            let left = auth::parse_iso(actual);
            let right = auth::parse_iso(value);
            let matched = if operator == "lte" { left <= right } else { left >= right };
            if !matched {
                return Ok(false);
            }
        }
    }
    for (field, actual) in [
        ("city", candidate.city.as_deref()),
        ("state", candidate.state.as_deref()),
        ("country", candidate.country.as_deref()),
        ("make", candidate.make.as_deref()),
        ("model", candidate.model.as_deref()),
        ("lensModel", candidate.lens_model.as_deref()),
        ("descriptionText", candidate.description.as_deref()),
    ] {
        if field == "descriptionText" {
            continue;
        }
        if let Some(value) = body.get(field) {
            let matched = match value {
                Value::Null => actual.is_none(),
                Value::String(expected) => actual == Some(expected.as_str()),
                _ => false,
            };
            if !matched {
                return Ok(false);
            }
        }
    }
    if let Some(value) = body.get("rating") {
        let matched = match value {
            Value::Null => candidate.rating.is_none(),
            Value::Number(number) => candidate.rating.map(|rating| rating as f64) == number.as_f64(),
            _ => false,
        };
        if !matched {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("description").and_then(Value::as_str) {
        let actual = normalize_for_search(candidate.description.as_deref().unwrap_or(""));
        if !actual.contains(&normalize_for_search(value)) {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("originalFileName").and_then(Value::as_str) {
        let actual = normalize_for_search(&asset.original_file_name);
        if !actual.contains(&normalize_for_search(value)) {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("originalPath").and_then(Value::as_str) {
        let actual = normalize_for_search(&asset.original_path);
        if !actual.contains(&normalize_for_search(value)) {
            return Ok(false);
        }
    }
    if let Some(value) = body.get("ocr").and_then(Value::as_str) {
        let _ = value;
        return Ok(false);
    }
    if let Some(value) = body.get("tagIds") {
        if value.is_null() {
            if !asset_tags(state, &asset.id).await?.is_empty() {
                return Ok(false);
            }
        } else if let Some(items) = value.as_array() {
            let tags = asset_tags(state, &asset.id).await?;
            let expected = items.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            if !expected.is_empty() && !expected.iter().any(|id| tags.contains(*id)) {
                return Ok(false);
            }
        }
    }
    if let Some(items) = body.get("albumIds").and_then(Value::as_array) {
        let albums = asset_albums(state, &asset.id).await?;
        if !items
            .iter()
            .filter_map(Value::as_str)
            .any(|id| albums.contains(id))
        {
            return Ok(false);
        }
    }
    if let Some(items) = body.get("personIds").and_then(Value::as_array) {
        let people = asset_people(state, &asset.id).await?;
        if !items
            .iter()
            .filter_map(Value::as_str)
            .any(|id| people.contains(id))
        {
            return Ok(false);
        }
    }
    let has_trashed_query = body.get("trashedBefore").is_some()
        || body.get("trashedAfter").is_some()
        || body
            .get("filter")
            .and_then(|value| value.get("trashedAt"))
            .is_some();
    let with_deleted = body
        .get("withDeleted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || has_trashed_query
        || body
            .get("isOffline")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if !with_deleted && asset.deleted_at.is_some() {
        return Ok(false);
    }
    Ok(true)
}

async fn matches_filter_fields(
    state: &AppState,
    candidate: &SearchCandidate,
    filter: &Value,
) -> ApiResult<bool> {
    let Some(object) = filter.as_object() else {
        return Ok(true);
    };
    let asset = &candidate.asset;
    if let Some(value) = object.get("id") {
        let matched = match value {
            Value::Object(map) => {
                map.get("eq")
                    .and_then(Value::as_str)
                    .map(|id| asset.id == id)
                    .unwrap_or(true)
                    && map
                        .get("ne")
                        .and_then(Value::as_str)
                        .map(|id| asset.id != id)
                        .unwrap_or(true)
            }
            _ => true,
        };
        if !matched {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("libraryId") {
        let matched = nullable_string_matches(asset.library_id.as_deref(), filter, false, false);
        if !matched {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("type") {
        if !enum_matches(&asset.asset_type, filter) {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("visibility") {
        if !enum_matches(&asset.visibility, filter) {
            return Ok(false);
        }
    }
    for (field, actual) in [
        ("isFavorite", asset.is_favorite),
        ("isOffline", asset.is_offline),
        ("isMotion", asset.live_photo_video_id.is_some()),
    ] {
        if let Some(filter) = object.get(field) {
            if !bool_matches(actual, filter) {
                return Ok(false);
            }
        }
    }
    if let Some(filter) = object.get("isEncoded") {
        if !bool_matches(asset_has_encoded_video(state, &asset.id).await?, filter) {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("hasAlbums") {
        if !bool_matches(!asset_albums(state, &asset.id).await?.is_empty(), filter) {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("hasPeople") {
        if !bool_matches(!asset_people(state, &asset.id).await?.is_empty(), filter) {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("hasTags") {
        if !bool_matches(!asset_tags(state, &asset.id).await?.is_empty(), filter) {
            return Ok(false);
        }
    }
    for (field, actual) in [
        ("city", candidate.city.as_deref()),
        ("state", candidate.state.as_deref()),
        ("country", candidate.country.as_deref()),
        ("make", candidate.make.as_deref()),
        ("model", candidate.model.as_deref()),
        ("lensModel", candidate.lens_model.as_deref()),
    ] {
        if let Some(filter) = object.get(field) {
            if !nullable_string_matches(actual, filter, false, false) {
                return Ok(false);
            }
        }
    }
    for (field, actual) in [
        ("description", candidate.description.as_deref()),
        ("originalFileName", Some(asset.original_file_name.as_str())),
        ("originalPath", Some(asset.original_path.as_str())),
    ] {
        if let Some(filter) = object.get(field) {
            if !nullable_string_matches(actual, filter, true, true) {
                return Ok(false);
            }
        }
    }
    if let Some(filter) = object.get("rating") {
        if !number_matches(candidate.rating.map(|value| value as f64), filter) {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("fileSizeInBytes") {
        if !number_matches(candidate.file_size.map(|value| value as f64), filter) {
            return Ok(false);
        }
    }
    for (field, actual) in [
        ("takenAt", Some(asset.file_created_at.as_str())),
        ("createdAt", Some(asset.created_at.as_str())),
        ("updatedAt", Some(asset.updated_at.as_str())),
        ("trashedAt", asset.deleted_at.as_deref()),
    ] {
        if let Some(filter) = object.get(field) {
            if !date_matches(actual, filter) {
                return Ok(false);
            }
        }
    }
    if let Some(filter) = object.get("personIds") {
        let people = asset_people(state, &asset.id).await?;
        if !ids_matches(&people, filter) {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("tagIds") {
        let tags = asset_tags(state, &asset.id).await?;
        if !ids_matches(&tags, filter) {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("albumIds") {
        let albums = asset_albums(state, &asset.id).await?;
        if !ids_matches(&albums, filter) {
            return Ok(false);
        }
    }
    if let Some(filter) = object.get("checksum") {
        if let Value::Object(map) = filter {
            for (operator, expected) in map {
                let matched = match operator.as_str() {
                    "eq" => expected
                        .as_str()
                        .map(|value| checksum_equal(&asset.checksum, value))
                        .unwrap_or(false),
                    "ne" => expected
                        .as_str()
                        .map(|value| !checksum_equal(&asset.checksum, value))
                        .unwrap_or(true),
                    "in" => expected
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .any(|value| checksum_equal(&asset.checksum, value))
                        })
                        .unwrap_or(false),
                    "notIn" => expected
                        .as_array()
                        .map(|items| {
                            !items
                                .iter()
                                .filter_map(Value::as_str)
                                .any(|value| checksum_equal(&asset.checksum, value))
                        })
                        .unwrap_or(true),
                    _ => true,
                };
                if !matched {
                    return Ok(false);
                }
            }
        }
    }
    if object.contains_key("encodedVideoPath") {
        return Ok(false);
    }
    if object.contains_key("ocr") {
        return Ok(false);
    }
    Ok(true)
}

async fn matches_filter_branch(
    state: &AppState,
    candidate: &SearchCandidate,
    filter: &Value,
) -> ApiResult<bool> {
    if !matches_filter_fields(state, candidate, filter).await? {
        return Ok(false);
    }
    if let Some(branches) = filter.get("or").and_then(Value::as_array) {
        if !branches.is_empty() {
            let mut any = false;
            for branch in branches {
                if matches_filter_fields(state, candidate, branch).await? {
                    any = true;
                    break;
                }
            }
            if !any {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub async fn candidate_matches(
    state: &AppState,
    candidate: &SearchCandidate,
    body: &Value,
) -> ApiResult<bool> {
    if !matches_legacy_fields(state, candidate, body).await? {
        return Ok(false);
    }
    if let Some(filter) = body.get("filter") {
        if !matches_filter_branch(state, candidate, filter).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn decode_smart_cursor(cursor: &str) -> ApiResult<f32> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| ApiError::BadRequest("Invalid cursor".to_string()))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::BadRequest("Invalid cursor".to_string()))?;
    value
        .get("distance")
        .and_then(Value::as_f64)
        .map(|value| value as f32)
        .ok_or_else(|| ApiError::BadRequest("Invalid cursor".to_string()))
}

pub fn encode_smart_cursor(distance: f32) -> String {
    use base64::Engine as _;
    let payload = serde_json::json!({ "distance": distance }).to_string();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.as_bytes())
}

pub async fn count_matching(
    state: &AppState,
    auth: &CurrentAuth,
    body: &Value,
) -> ApiResult<i64> {
    let visibility = body.get("visibility").and_then(Value::as_str);
    let user_ids = search_user_ids(state, auth, visibility).await?;
    let candidate_ids = crate::text_index::asset_candidate_ids(state, &user_ids, body).await?;
    let candidates = load_candidates_filtered(state, &user_ids, false, candidate_ids.as_ref()).await?;
    let mut total = 0i64;
    for (candidate, _) in candidates {
        if candidate_matches(state, &candidate, body).await? {
            total += 1;
        }
    }
    Ok(total)
}

#[allow(dead_code)]
fn _unused(row: &turso::Row) -> ApiResult<()> {
    let _ = bool_int(row, 0)?;
    let _ = integer(row, 0)?;
    Ok(())
}
