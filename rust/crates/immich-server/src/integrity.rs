use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sha1::{Digest, Sha1};

use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub const TYPES: [&str; 3] = ["untracked_file", "missing_file", "checksum_mismatch"];

fn walk_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            walk_files(&path, out);
        } else if metadata.is_file() {
            out.push(path);
        }
    }
}

async fn tracked_paths(state: &AppState) -> ApiResult<HashSet<String>> {
    let conn = state.db.connect().await?;
    let mut tracked = HashSet::new();
    for query in [
        "SELECT originalPath FROM asset",
        "SELECT path FROM asset_file",
        "SELECT thumbnailPath FROM person WHERE thumbnailPath IS NOT NULL AND thumbnailPath != ''",
        "SELECT path FROM asset_upload",
    ] {
        let mut rows = conn.query(query, ()).await?;
        while let Some(row) = rows.next().await? {
            let value = crate::db::text(&row, 0)?;
            if !value.is_empty() {
                tracked.insert(value);
            }
        }
    }
    Ok(tracked)
}

async fn report_counts(state: &AppState) -> ApiResult<(i64, i64, i64)> {
    let conn = state.db.connect().await?;
    let mut missing = 0;
    let mut untracked = 0;
    let mut checksum = 0;
    let mut rows = conn
        .query("SELECT type, COUNT(*) FROM integrity_report GROUP BY type", ())
        .await?;
    while let Some(row) = rows.next().await? {
        let kind = crate::db::text(&row, 0)?;
        let count = crate::db::integer(&row, 1)?;
        match kind.as_str() {
            "missing_file" => missing = count,
            "untracked_file" => untracked = count,
            "checksum_mismatch" => checksum = count,
            _ => {}
        }
    }
    Ok((missing, untracked, checksum))
}

async fn upsert_report(
    state: &AppState,
    kind: &str,
    path: &str,
    asset_id: Option<&str>,
    file_asset_id: Option<&str>,
) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let now = auth::now_iso();
    conn.execute(
        "INSERT INTO integrity_report (id, type, path, createdAt, assetId, fileAssetId) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(type, path) DO UPDATE SET assetId = excluded.assetId, fileAssetId = excluded.fileAssetId",
        vec![
            turso::Value::Text(uuid::Uuid::new_v4().to_string()),
            turso::Value::Text(kind.to_string()),
            turso::Value::Text(path.to_string()),
            turso::Value::Text(now),
            asset_id
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
            file_asset_id
                .map(|value| turso::Value::Text(value.to_string()))
                .unwrap_or(turso::Value::Null),
        ],
    )
    .await?;
    Ok(())
}

async fn delete_report(state: &AppState, id: &str) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    conn.execute(
        "DELETE FROM integrity_report WHERE id = ?1",
        vec![turso::Value::Text(id.to_string())],
    )
    .await?;
    Ok(())
}

async fn prune_report(state: &AppState, id: &str) -> ApiResult<()> {
    delete_report(state, id).await
}

pub struct ReportRow {
    pub id: String,
    pub kind: String,
    pub path: String,
    asset_id: Option<String>,
    file_asset_id: Option<String>,
}

async fn reports_by_type(state: &AppState, kind: &str) -> ApiResult<Vec<ReportRow>> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, type, path, assetId, fileAssetId FROM integrity_report WHERE type = ?1 ORDER BY createdAt DESC, id DESC",
            vec![turso::Value::Text(kind.to_string())],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(ReportRow {
            id: crate::db::text(&row, 0)?,
            kind: crate::db::text(&row, 1)?,
            path: crate::db::text(&row, 2)?,
            asset_id: crate::db::opt_text(&row, 3)?,
            file_asset_id: crate::db::opt_text(&row, 4)?,
        });
    }
    Ok(out)
}

pub async fn refresh_untracked(state: &AppState) -> ApiResult<()> {
    let tracked = tracked_paths(state).await?;
    let reports = reports_by_type(state, "untracked_file").await?;
    for report in reports {
        let resolved = resolve_integrity_path(state, &report.path, report.asset_id.as_deref()).await?;
        if tracked.contains(&report.path) || !resolved.exists() {
            prune_report(state, &report.id).await?;
        }
    }
    Ok(())
}

pub async fn scan_untracked(state: &AppState, refresh_only: bool) -> ApiResult<()> {
    refresh_untracked(state).await?;
    if refresh_only {
        return Ok(());
    }
    let tracked = tracked_paths(state).await?;
    let mut files = Vec::new();
    for folder in ["upload", "library", "encoded-video", "thumbs"] {
        walk_files(&state.config.media_location.join(folder), &mut files);
    }
    for file in files {
        let path = crate::media_path::logical_path(state, &file);
        if !tracked.contains(&path) {
            upsert_report(state, "untracked_file", &path, None, None).await?;
        }
    }
    Ok(())
}

pub async fn refresh_missing(state: &AppState) -> ApiResult<()> {
    let reports = reports_by_type(state, "missing_file").await?;
    for report in reports {
        let resolved = resolve_integrity_path(state, &report.path, report.asset_id.as_deref()).await?;
        if resolved.exists() {
            prune_report(state, &report.id).await?;
        }
    }
    Ok(())
}

async fn resolve_integrity_path(
    state: &AppState,
    path: &str,
    asset_id: Option<&str>,
) -> ApiResult<PathBuf> {
    if let Some(asset_id) = asset_id {
        if let Some(asset) = crate::routes_assets::get_asset_row(state, asset_id).await.ok().flatten() {
            return Ok(crate::routes_assets::resolve_asset_path(state, &asset));
        }
    }
    Ok(crate::media_path::resolve_path(state, path))
}

pub async fn scan_missing(state: &AppState, refresh_only: bool) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    if refresh_only {
        drop(conn);
        return refresh_missing(state).await;
    }
    let mut items: Vec<(String, String, Option<String>, Option<String>)> = Vec::new();
    let mut rows = conn
        .query(
            "SELECT id, originalPath FROM asset WHERE deletedAt IS NULL",
            (),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        items.push((
            crate::db::text(&row, 1)?,
            "asset".to_string(),
            Some(crate::db::text(&row, 0)?),
            None,
        ));
    }
    drop(rows);
    let mut rows = conn
        .query("SELECT id, path FROM asset_file", ())
        .await?;
    while let Some(row) = rows.next().await? {
        items.push((
            crate::db::text(&row, 1)?,
            "file".to_string(),
            None,
            Some(crate::db::text(&row, 0)?),
        ));
    }
    drop(rows);
    let existing = reports_by_type(state, "missing_file").await?;
    let mut existing_by_key: std::collections::HashMap<(Option<String>, Option<String>), String> =
        std::collections::HashMap::new();
    for report in existing {
        existing_by_key.insert((report.asset_id, report.file_asset_id), report.id);
    }
    for (path, _kind, asset_id, file_asset_id) in items {
        let resolved = if let Some(asset_id) = &asset_id {
            if let Some(asset) = crate::routes_assets::get_asset_row(state, asset_id).await? {
                crate::routes_assets::resolve_asset_path(state, &asset)
            } else {
                crate::media_path::resolve_path(state, &path)
            }
        } else {
            resolve_integrity_path(state, &path, None).await?
        };
        let exists = resolved.exists();
        let key = (asset_id.clone(), file_asset_id.clone());
        if exists {
            if let Some(report_id) = existing_by_key.remove(&key) {
                prune_report(state, &report_id).await?;
            }
        } else {
            upsert_report(
                state,
                "missing_file",
                &path,
                asset_id.as_deref(),
                file_asset_id.as_deref(),
            )
            .await?;
        }
    }
    Ok(())
}

fn file_sha1(path: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    Some(Sha1::digest(&bytes).to_vec())
}

pub async fn scan_checksums(state: &AppState, refresh_only: bool) -> ApiResult<()> {
    if refresh_only {
        let reports = reports_by_type(state, "checksum_mismatch").await?;
        for report in reports {
            let Some(asset_id) = &report.asset_id else {
                continue;
            };
            let Some(asset) = crate::routes_assets::get_asset_row(state, asset_id).await? else {
                prune_report(state, &report.id).await?;
                continue;
            };
            let path = crate::routes_assets::resolve_asset_path(state, &asset);
            match file_sha1(&path) {
                Some(hash) => {
                    if hash == asset.checksum {
                        prune_report(state, &report.id).await?;
                    }
                }
                None => {
                    prune_report(state, &report.id).await?;
                }
            }
        }
        return Ok(());
    }
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, originalPath, checksum FROM asset WHERE deletedAt IS NULL AND isExternal = 0",
            (),
        )
        .await?;
    let mut assets = Vec::new();
    while let Some(row) = rows.next().await? {
        let checksum = match row.get_value(2)? {
            turso::Value::Blob(bytes) => bytes,
            _ => Vec::new(),
        };
        assets.push((
            crate::db::text(&row, 0)?,
            crate::db::text(&row, 1)?,
            checksum,
        ));
    }
    drop(rows);
    let existing = reports_by_type(state, "checksum_mismatch").await?;
    let existing_by_asset: std::collections::HashMap<String, String> = existing
        .into_iter()
        .filter_map(|report| report.asset_id.map(|id| (id, report.id)))
        .collect();
    for (asset_id, original_path, checksum) in assets {
        let Some(asset) = crate::routes_assets::get_asset_row(state, &asset_id).await? else {
            continue;
        };
        let path = crate::routes_assets::resolve_asset_path(state, &asset);
        match file_sha1(&path) {
            Some(hash) => {
                if hash == checksum {
                    if let Some(report_id) = existing_by_asset.get(&asset_id) {
                        prune_report(state, report_id).await?;
                    }
                } else {
                    upsert_report(
                        state,
                        "checksum_mismatch",
                        &original_path,
                        Some(&asset_id),
                        None,
                    )
                    .await?;
                }
            }
            None => {
                if let Some(report_id) = existing_by_asset.get(&asset_id) {
                    prune_report(state, report_id).await?;
                }
            }
        }
    }
    Ok(())
}

pub async fn delete_reports_by_type(state: &AppState, kind: &str) -> ApiResult<()> {
    let reports = reports_by_type(state, kind).await?;
    let tracked = tracked_paths(state).await?;
    let conn = state.db.connect().await?;
    let now = auth::now_iso();
    for report in reports {
        if let Some(asset_id) = &report.asset_id {
            conn.execute(
                "UPDATE asset SET deletedAt = ?1, status = 'trashed', updatedAt = ?1, updateId = ?2 WHERE id = ?3 AND deletedAt IS NULL",
                vec![
                    turso::Value::Text(now.clone()),
                    turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                    turso::Value::Text(asset_id.clone()),
                ],
            )
            .await?;
        } else if let Some(file_id) = &report.file_asset_id {
            let mut file_rows = conn
                .query(
                    "SELECT path FROM asset_file WHERE id = ?1",
                    vec![turso::Value::Text(file_id.clone())],
                )
                .await?;
            if let Some(row) = file_rows.next().await? {
                let path = crate::db::text(&row, 0)?;
                let _ = tokio::fs::remove_file(crate::media_path::resolve_path(state, &path)).await;
            }
            drop(file_rows);
            conn.execute(
                "DELETE FROM asset_file WHERE id = ?1",
                vec![turso::Value::Text(file_id.clone())],
            )
            .await?;
        } else if !tracked.contains(&report.path) {
            let _ = tokio::fs::remove_file(crate::media_path::resolve_path(state, &report.path)).await;
        }
        delete_report(state, &report.id).await?;
    }
    Ok(())
}

pub async fn delete_report_by_id(state: &AppState, id: &str) -> ApiResult<()> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT type, path, assetId, fileAssetId FROM integrity_report WHERE id = ?1",
            vec![turso::Value::Text(id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::NotFound("Not found".to_string()));
    };
    let path = crate::db::text(&row, 1)?;
    let asset_id = crate::db::opt_text(&row, 2)?;
    let file_asset_id = crate::db::opt_text(&row, 3)?;
    drop(rows);
    let now = auth::now_iso();
    if let Some(asset_id) = asset_id {
        conn.execute(
            "UPDATE asset SET deletedAt = ?1, status = 'trashed', updatedAt = ?1, updateId = ?2 WHERE id = ?3",
            vec![
                turso::Value::Text(now),
                turso::Value::Text(uuid::Uuid::new_v4().to_string()),
                turso::Value::Text(asset_id),
            ],
        )
        .await?;
    } else if let Some(file_asset_id) = file_asset_id {
        let mut file_rows = conn
            .query(
                "SELECT path FROM asset_file WHERE id = ?1",
                vec![turso::Value::Text(file_asset_id.clone())],
            )
            .await?;
        if let Some(row) = file_rows.next().await? {
            let path = crate::db::text(&row, 0)?;
            let _ = tokio::fs::remove_file(crate::media_path::resolve_path(state, &path)).await;
        }
        drop(file_rows);
        conn.execute(
            "DELETE FROM asset_file WHERE id = ?1",
            vec![turso::Value::Text(file_asset_id)],
        )
        .await?;
    } else {
        let tracked = tracked_paths(state).await?;
        if !tracked.contains(&path) {
            let _ = tokio::fs::remove_file(crate::media_path::resolve_path(state, &path)).await;
        }
    }
    delete_report(state, id).await?;
    Ok(())
}

pub async fn summary(state: &AppState) -> ApiResult<serde_json::Value> {
    let (missing, untracked, checksum) = report_counts(state).await?;
    Ok(serde_json::json!({
        "missing_file": missing,
        "untracked_file": untracked,
        "checksum_mismatch": checksum,
    }))
}

pub async fn report_list(
    state: &AppState,
    kind: &str,
    cursor: Option<&str>,
    limit: usize,
) -> ApiResult<serde_json::Value> {
    let conn = state.db.connect().await?;
    let limit = limit.clamp(1, 1000);
    let mut query = String::from(
        "SELECT id, type, path, assetId, fileAssetId, createdAt FROM integrity_report WHERE type = ?1",
    );
    let mut params = vec![turso::Value::Text(kind.to_string())];
    if let Some(cursor) = cursor {
        query.push_str(" AND id <= ?2");
        params.push(turso::Value::Text(cursor.to_string()));
    }
    query.push_str(&format!(" ORDER BY id DESC LIMIT {}", limit + 1));
    let mut rows = conn.query(&query, params).await?;
    let mut items = Vec::new();
    let mut next_cursor = None;
    while let Some(row) = rows.next().await? {
        if items.len() == limit {
            next_cursor = Some(crate::db::text(&row, 0)?);
            break;
        }
        items.push(serde_json::json!({
            "id": crate::db::text(&row, 0)?,
            "type": crate::db::text(&row, 1)?,
            "path": crate::db::text(&row, 2)?,
            "assetId": crate::db::opt_text(&row, 3)?,
            "fileAssetId": crate::db::opt_text(&row, 4)?,
            "createdAt": crate::db::text(&row, 5)?,
        }));
    }
    let mut body = serde_json::Map::new();
    body.insert("items".to_string(), serde_json::Value::Array(items));
    if let Some(cursor) = next_cursor {
        body.insert("nextCursor".to_string(), serde_json::Value::String(cursor));
    }
    Ok(serde_json::Value::Object(body))
}

pub async fn report_csv(state: &AppState, kind: &str) -> ApiResult<String> {
    let mut out = String::from("id,type,assetId,fileAssetId,path\n");
    for report in reports_by_type(state, kind).await? {
        out.push_str(&format!(
            "{},{},{},{},\"{}\"\n",
            report.id,
            report.kind,
            report.asset_id.as_deref().unwrap_or("null"),
            report.file_asset_id.as_deref().unwrap_or("null"),
            report.path.replace('"', "\"\"")
        ));
    }
    Ok(out)
}

pub async fn report_by_id(state: &AppState, id: &str) -> ApiResult<ReportRow> {
    let conn = state.db.connect().await?;
    let mut rows = conn
        .query(
            "SELECT id, type, path, assetId, fileAssetId FROM integrity_report WHERE id = ?1",
            vec![turso::Value::Text(id.to_string())],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(ApiError::NotFound("Not found".to_string()));
    };
    Ok(ReportRow {
        id: crate::db::text(&row, 0)?,
        kind: crate::db::text(&row, 1)?,
        path: crate::db::text(&row, 2)?,
        asset_id: crate::db::opt_text(&row, 3)?,
        file_asset_id: crate::db::opt_text(&row, 4)?,
    })
}

pub async fn report_file_path(state: &AppState, id: &str) -> ApiResult<ReportRow> {
    report_by_id(state, id).await
}
