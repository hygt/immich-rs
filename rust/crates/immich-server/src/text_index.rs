use std::collections::HashSet;

use serde_json::Value;

use crate::db::{opt_text, text};
use crate::error::ApiResult;
use crate::search_core::normalize_for_search;
use crate::state::AppState;

fn trigrams(normalized: &str) -> Vec<String> {
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for window in chars.windows(3) {
        let token: String = window.iter().collect();
        if !out.contains(&token) {
            out.push(token);
        }
    }
    out
}

fn literal_needle(value: &str) -> Option<String> {
    let normalized = normalize_for_search(value);
    if normalized.chars().count() < 3 {
        None
    } else {
        Some(normalized)
    }
}

fn pattern_needles(value: &str) -> Vec<String> {
    let normalized = normalize_for_search(value);
    let mut needles = Vec::new();
    let mut segment = String::new();
    for character in normalized.chars() {
        if character == '%' || character == '_' {
            if segment.chars().count() >= 3 && !needles.contains(&segment) {
                needles.push(segment.clone());
            }
            segment.clear();
        } else {
            segment.push(character);
        }
    }
    if segment.chars().count() >= 3 && !needles.contains(&segment) {
        needles.push(segment);
    }
    needles
}

fn asset_field_needles(value: &Value) -> Vec<String> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut needles = Vec::new();
    for (operator, expected) in object {
        let candidates: Vec<String> = match operator.as_str() {
            "eq" | "startsWith" | "endsWith" => expected
                .as_str()
                .and_then(literal_needle)
                .into_iter()
                .collect(),
            "like" => expected
                .as_str()
                .map(pattern_needles)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        for needle in candidates {
            if !needles.contains(&needle) {
                needles.push(needle);
            }
        }
    }
    needles
}

fn exif_filter_values(value: &Value) -> Option<Vec<String>> {
    let Some(object) = value.as_object() else {
        return None;
    };
    let mut values = Vec::new();
    for (operator, expected) in object {
        match operator.as_str() {
            "eq" => {
                let value = expected.as_str()?.to_string();
                values.push(value);
            }
            "in" => {
                let items = expected.as_array()?;
                let mut list = Vec::new();
                for item in items {
                    list.push(item.as_str()?.to_string());
                }
                if list.is_empty() {
                    return None;
                }
                values.extend(list);
            }
            "ne" | "notIn" => {}
            _ => return None,
        }
    }
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

fn intersects_current(current: &mut Option<HashSet<String>>, next: HashSet<String>) {
    *current = Some(match current.take() {
        Some(existing) => existing.intersection(&next).cloned().collect(),
        None => next,
    });
}

async fn query_asset_trigram(
    conn: &turso::Connection,
    field: &str,
    needle: &str,
    owner_ids: &[String],
) -> ApiResult<HashSet<String>> {
    let tokens = trigrams(needle);
    if tokens.is_empty() {
        return Ok(HashSet::new());
    }
    let mut params = vec![turso::Value::Text(field.to_string())];
    let token_placeholders = tokens
        .iter()
        .map(|token| {
            params.push(turso::Value::Text(token.clone()));
            format!("?{}", params.len())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let owner_placeholders = owner_ids
        .iter()
        .map(|owner| {
            params.push(turso::Value::Text(owner.clone()));
            format!("?{}", params.len())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let count_index = params.len() + 1;
    let token_count = tokens.len();
    let sql = format!(
        "SELECT t.assetId FROM asset_text_trigram t JOIN asset a ON a.id = t.assetId WHERE t.field = ?1 AND t.token IN ({token_placeholders}) AND a.ownerId IN ({owner_placeholders}) GROUP BY t.assetId HAVING COUNT(DISTINCT t.token) = ?{count_index}"
    );
    params.push(turso::Value::Integer(token_count as i64));
    let mut rows = conn.query(sql, params).await?;
    let mut out = HashSet::new();
    while let Some(row) = rows.next().await? {
        out.insert(text(&row, 0)?);
    }
    Ok(out)
}

async fn query_asset_exif_values(
    conn: &turso::Connection,
    column: &str,
    values: &[String],
    owner_ids: &[String],
) -> ApiResult<HashSet<String>> {
    let mut params = Vec::new();
    let value_placeholders = values
        .iter()
        .map(|value| {
            params.push(turso::Value::Text(value.clone()));
            format!("?{}", params.len())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let owner_placeholders = owner_ids
        .iter()
        .map(|owner| {
            params.push(turso::Value::Text(owner.clone()));
            format!("?{}", params.len())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT a.id FROM asset a JOIN asset_exif e ON e.assetId = a.id WHERE a.ownerId IN ({owner_placeholders}) AND e.{column} IN ({value_placeholders})"
    );
    let mut rows = conn.query(sql, params).await?;
    let mut out = HashSet::new();
    while let Some(row) = rows.next().await? {
        out.insert(text(&row, 0)?);
    }
    Ok(out)
}

pub async fn asset_candidate_ids(
    state: &AppState,
    owner_ids: &[String],
    body: &Value,
) -> ApiResult<Option<HashSet<String>>> {
    if owner_ids.is_empty() {
        return Ok(Some(HashSet::new()));
    }
    let conn = state.db.connect().await?;
    let mut current: Option<HashSet<String>> = None;
    for (field, key) in [
        ("originalFileName", "filename"),
        ("description", "description"),
    ] {
        if let Some(value) = body.get(field).and_then(Value::as_str) {
            if let Some(needle) = literal_needle(value) {
                let ids = query_asset_trigram(&conn, key, &needle, owner_ids).await?;
                intersects_current(&mut current, ids);
            }
        }
    }
    for (field, column) in [
        ("city", "city"),
        ("state", "state"),
        ("country", "country"),
        ("make", "make"),
        ("model", "model"),
        ("lensModel", "lensModel"),
    ] {
        if let Some(value) = body.get(field).and_then(Value::as_str) {
            let ids = query_asset_exif_values(&conn, column, &[value.to_string()], owner_ids).await?;
            intersects_current(&mut current, ids);
        }
    }
    if let Some(filter) = body.get("filter") {
        for (field, key) in [
            ("originalFileName", "filename"),
            ("description", "description"),
        ] {
            if let Some(value) = filter.get(field) {
                let needles = asset_field_needles(value);
                for needle in needles {
                    let ids = query_asset_trigram(&conn, key, &needle, owner_ids).await?;
                    intersects_current(&mut current, ids);
                }
            }
        }
        for (field, column) in [
            ("city", "city"),
            ("state", "state"),
            ("country", "country"),
            ("make", "make"),
            ("model", "model"),
            ("lensModel", "lensModel"),
        ] {
            if let Some(value) = filter.get(field) {
                if let Some(values) = exif_filter_values(value) {
                    let ids = query_asset_exif_values(&conn, column, &values, owner_ids).await?;
                    intersects_current(&mut current, ids);
                }
            }
        }
    }
    Ok(current)
}

pub async fn person_candidate_ids(
    conn: &turso::Connection,
    owner_id: &str,
    name: &str,
) -> ApiResult<Option<HashSet<String>>> {
    let Some(needle) = literal_needle(name) else {
        return Ok(None);
    };
    let tokens = trigrams(&needle);
    if tokens.is_empty() {
        return Ok(None);
    }
    let mut params = vec![turso::Value::Text(owner_id.to_string())];
    for token in &tokens {
        params.push(turso::Value::Text(token.clone()));
    }
    let placeholders = (2..=params.len())
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let count_index = params.len() + 1;
    params.push(turso::Value::Integer(tokens.len() as i64));
    let sql = format!(
        "SELECT pt.personGroupId FROM person_text_trigram pt WHERE pt.ownerId = ?1 AND pt.token IN ({placeholders}) GROUP BY pt.personGroupId HAVING COUNT(DISTINCT pt.token) = ?{count_index}"
    );
    let mut rows = conn.query(sql, params).await?;
    let mut out = HashSet::new();
    while let Some(row) = rows.next().await? {
        out.insert(text(&row, 0)?);
    }
    Ok(Some(out))
}

pub async fn refresh_asset(conn: &turso::Connection, asset_id: &str) -> ApiResult<()> {
    let mut rows = conn
        .query(
            "SELECT a.originalFileName, COALESCE(e.description, '') FROM asset a LEFT JOIN asset_exif e ON e.assetId = a.id WHERE a.id = ?1",
            vec![turso::Value::Text(asset_id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(());
    };
    let filename = normalize_for_search(&text(&row, 0)?);
    let description = normalize_for_search(&opt_text(&row, 1)?.unwrap_or_default());
    drop(rows);
    conn.execute(
        "DELETE FROM asset_text_trigram WHERE assetId = ?1",
        vec![turso::Value::Text(asset_id.to_string())],
    )
    .await?;
    conn.execute(
        "INSERT INTO asset_text_index (assetId, filename, description) VALUES (?1, ?2, ?3) ON CONFLICT(assetId) DO UPDATE SET filename = excluded.filename, description = excluded.description",
        vec![
            turso::Value::Text(asset_id.to_string()),
            turso::Value::Text(filename.clone()),
            turso::Value::Text(description.clone()),
        ],
    )
    .await?;
    for (field, value) in [("filename", &filename), ("description", &description)] {
        for token in trigrams(value) {
            conn.execute(
                "INSERT OR IGNORE INTO asset_text_trigram (assetId, field, token) VALUES (?1, ?2, ?3)",
                vec![
                    turso::Value::Text(asset_id.to_string()),
                    turso::Value::Text(field.to_string()),
                    turso::Value::Text(token),
                ],
            )
            .await?;
        }
    }
    Ok(())
}

pub async fn refresh_person(
    conn: &turso::Connection,
    owner_id: &str,
    person_group_id: &str,
) -> ApiResult<()> {
    let mut rows = conn
        .query(
            "SELECT name FROM person WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Text(person_group_id.to_string()),
            ],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        conn.execute(
            "DELETE FROM person_text_trigram WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Text(person_group_id.to_string()),
            ],
        )
        .await?;
        conn.execute(
            "DELETE FROM person_text_index WHERE ownerId = ?1 AND personGroupId = ?2",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Text(person_group_id.to_string()),
            ],
        )
        .await?;
        return Ok(());
    };
    let normalized = normalize_for_search(&text(&row, 0)?);
    drop(rows);
    conn.execute(
        "DELETE FROM person_text_trigram WHERE ownerId = ?1 AND personGroupId = ?2",
        vec![
            turso::Value::Text(owner_id.to_string()),
            turso::Value::Text(person_group_id.to_string()),
        ],
    )
    .await?;
    conn.execute(
        "INSERT INTO person_text_index (ownerId, personGroupId, name) VALUES (?1, ?2, ?3) ON CONFLICT(ownerId, personGroupId) DO UPDATE SET name = excluded.name",
        vec![
            turso::Value::Text(owner_id.to_string()),
            turso::Value::Text(person_group_id.to_string()),
            turso::Value::Text(normalized.clone()),
        ],
    )
    .await?;
    for token in trigrams(&normalized) {
        conn.execute(
            "INSERT OR IGNORE INTO person_text_trigram (ownerId, personGroupId, token) VALUES (?1, ?2, ?3)",
            vec![
                turso::Value::Text(owner_id.to_string()),
                turso::Value::Text(person_group_id.to_string()),
                turso::Value::Text(token),
            ],
        )
        .await?;
    }
    Ok(())
}

async fn ensure_indexed_inner(conn: &turso::Connection) -> ApiResult<()> {
    conn.execute(
        "DELETE FROM asset_text_index WHERE assetId NOT IN (SELECT id FROM asset)",
        (),
    )
    .await?;
    let mut asset_rows = conn
        .query(
            "SELECT a.id FROM asset a LEFT JOIN asset_text_index i ON i.assetId = a.id WHERE i.assetId IS NULL",
            (),
        )
        .await?;
    let mut missing_assets = Vec::new();
    while let Some(row) = asset_rows.next().await? {
        missing_assets.push(text(&row, 0)?);
    }
    drop(asset_rows);
    for asset_id in missing_assets {
        refresh_asset(conn, &asset_id).await?;
    }
    conn.execute(
        "DELETE FROM person_text_index WHERE NOT EXISTS (SELECT 1 FROM person p WHERE p.ownerId = person_text_index.ownerId AND p.personGroupId = person_text_index.personGroupId)",
        (),
    )
    .await?;
    let mut person_rows = conn
        .query(
            "SELECT p.ownerId, p.personGroupId FROM person p LEFT JOIN person_text_index i ON i.ownerId = p.ownerId AND i.personGroupId = p.personGroupId WHERE i.personGroupId IS NULL",
            (),
        )
        .await?;
    let mut missing_people = Vec::new();
    while let Some(row) = person_rows.next().await? {
        missing_people.push((text(&row, 0)?, text(&row, 1)?));
    }
    drop(person_rows);
    for (owner_id, person_group_id) in missing_people {
        refresh_person(conn, &owner_id, &person_group_id).await?;
    }
    Ok(())
}

pub async fn ensure_indexed(state: &AppState) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute_batch("BEGIN IMMEDIATE").await?;
    let result = ensure_indexed_inner(&conn).await;
    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT").await?;
            Ok(())
        }
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

pub async fn stats(state: &AppState) -> ApiResult<Value> {
    let conn = state.db.connect().await?;
    let mut counts = Vec::new();
    for (name, sql) in [
        ("assets", "SELECT COUNT(*) FROM asset"),
        ("assetIndexed", "SELECT COUNT(*) FROM asset_text_index"),
        ("assetTrigrams", "SELECT COUNT(*) FROM asset_text_trigram"),
        ("people", "SELECT COUNT(*) FROM person"),
        ("peopleIndexed", "SELECT COUNT(*) FROM person_text_index"),
        ("peopleTrigrams", "SELECT COUNT(*) FROM person_text_trigram"),
    ] {
        let mut rows = conn.query(sql, ()).await?;
        let value = match rows.next().await? {
            Some(row) => crate::db::integer(&row, 0)?,
            None => 0,
        };
        counts.push((name, value));
    }
    let mut object = serde_json::Map::new();
    for (name, value) in counts {
        object.insert(name.to_string(), Value::Number(value.into()));
    }
    Ok(Value::Object(object))
}
