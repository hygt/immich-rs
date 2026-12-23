use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Instant;

use serde_json::{Value, json};
use turso::{Connection, Value as TursoValue};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub const KINDS: &[&str] = &["smart_search", "face_search"];

const MAGIC: &[u8; 8] = b"IMMANN01";
const MAX_SCOPE_ENTRIES_FOR_LISTS: usize = 64;

#[derive(Clone)]
struct IndexEntry {
    id: String,
    vector: Vec<f32>,
}

#[derive(Clone)]
struct IndexList {
    centroid: Vec<f32>,
    entries: Vec<IndexEntry>,
}

#[derive(Clone, Default)]
struct ScopeIndex {
    lists: Vec<IndexList>,
    count: usize,
}

pub struct VectorIndex {
    kind: String,
    dim: usize,
    generation: i64,
    scopes: HashMap<String, ScopeIndex>,
    dirty: bool,
}

pub struct Hit {
    pub id: String,
    pub distance: f32,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, Arc<RwLock<VectorIndex>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn sidecar_path(state: &AppState, kind: &str) -> PathBuf {
    PathBuf::from(format!("{}.{kind}.ann", state.config.database_path.display()))
}

fn normalize_vector(vector: &[f32]) -> Vec<f32> {
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm <= f32::EPSILON {
        vec![0.0; vector.len()]
    } else {
        vector.iter().map(|value| value / norm).collect()
    }
}

fn dot(left: &[f32], right: &[f32]) -> f32 {
    left.iter().zip(right.iter()).map(|(a, b)| a * b).sum()
}

fn distance_from_normalized(query: &[f32], vector: &[f32]) -> f32 {
    if query.len() != vector.len() || query.len() != vector.len() {
        return f32::INFINITY;
    }
    1.0 - dot(query, vector)
}

fn cached(path: &Path) -> Option<Arc<RwLock<VectorIndex>>> {
    CACHE
        .lock()
        .ok()
        .and_then(|map| map.get(path).cloned())
}

fn insert_cache(path: PathBuf, index: Arc<RwLock<VectorIndex>>) {
    if let Ok(mut map) = CACHE.lock() {
        map.insert(path, index);
    }
}

fn remove_cache(path: &Path) {
    if let Ok(mut map) = CACHE.lock() {
        map.remove(path);
    }
}

fn read_u32(reader: &mut impl Read) -> Result<u32, String> {
    let mut bytes = [0u8; 4];
    reader
        .read_exact(&mut bytes)
        .map_err(|error| format!("Unable to read index: {error}"))?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_i64(reader: &mut impl Read) -> Result<i64, String> {
    let mut bytes = [0u8; 8];
    reader
        .read_exact(&mut bytes)
        .map_err(|error| format!("Unable to read index: {error}"))?;
    Ok(i64::from_le_bytes(bytes))
}

fn read_f32(reader: &mut impl Read) -> Result<f32, String> {
    let mut bytes = [0u8; 4];
    reader
        .read_exact(&mut bytes)
        .map_err(|error| format!("Unable to read index: {error}"))?;
    Ok(f32::from_le_bytes(bytes))
}

fn read_string(reader: &mut impl Read) -> Result<String, String> {
    let length = read_u32(reader)? as usize;
    if length > 4096 {
        return Err("Corrupt index string length".to_string());
    }
    let mut bytes = vec![0u8; length];
    reader
        .read_exact(&mut bytes)
        .map_err(|error| format!("Unable to read index: {error}"))?;
    String::from_utf8(bytes).map_err(|_| "Corrupt index string".to_string())
}

fn read_vector(reader: &mut impl Read, dim: usize) -> Result<Vec<f32>, String> {
    let mut vector = Vec::with_capacity(dim);
    for _ in 0..dim {
        vector.push(read_f32(reader)?);
    }
    Ok(vector)
}

fn write_string(writer: &mut impl Write, value: &str) -> Result<(), String> {
    let bytes = value.as_bytes();
    writer
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .map_err(|error| format!("Unable to write index: {error}"))?;
    writer
        .write_all(bytes)
        .map_err(|error| format!("Unable to write index: {error}"))
}

fn write_vector(writer: &mut impl Write, vector: &[f32]) -> Result<(), String> {
    for value in vector {
        writer
            .write_all(&value.to_le_bytes())
            .map_err(|error| format!("Unable to write index: {error}"))?;
    }
    Ok(())
}

impl VectorIndex {
    fn entry_count(&self) -> usize {
        self.scopes.values().map(|scope| scope.count).sum()
    }

    fn scoped_entry_count(&self, scopes: &[String]) -> usize {
        scopes
            .iter()
            .filter_map(|scope| self.scopes.get(scope))
            .map(|scope| scope.count)
            .sum()
    }

    fn write_to_path(&self, path: &Path) -> Result<(), String> {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let temp_path = path.with_extension(format!("ann.tmp.{}", std::process::id()));
        let file = fs::File::create(&temp_path).map_err(|error| error.to_string())?;
        let mut writer = BufWriter::new(file);
        writer.write_all(MAGIC).map_err(|error| error.to_string())?;
        write_string(&mut writer, &self.kind)?;
        writer
            .write_all(&(self.dim as u32).to_le_bytes())
            .map_err(|error| error.to_string())?;
        writer
            .write_all(&self.generation.to_le_bytes())
            .map_err(|error| error.to_string())?;
        writer
            .write_all(&(self.scopes.len() as u32).to_le_bytes())
            .map_err(|error| error.to_string())?;
        for (scope_id, scope) in &self.scopes {
            write_string(&mut writer, scope_id)?;
            writer
                .write_all(&(scope.lists.len() as u32).to_le_bytes())
                .map_err(|error| error.to_string())?;
            for list in &scope.lists {
                write_vector(&mut writer, &list.centroid)?;
                writer
                    .write_all(&(list.entries.len() as u32).to_le_bytes())
                    .map_err(|error| error.to_string())?;
                for entry in &list.entries {
                    write_string(&mut writer, &entry.id)?;
                    write_vector(&mut writer, &entry.vector)?;
                }
            }
        }
        writer.flush().map_err(|error| error.to_string())?;
        drop(writer);
        fs::rename(&temp_path, path).map_err(|error| error.to_string())
    }

    fn read_from_path(path: &Path, expected_kind: &str) -> Result<Self, String> {
        let file = fs::File::open(path).map_err(|error| error.to_string())?;
        let mut reader = BufReader::new(file);
        let mut magic = [0u8; 8];
        reader
            .read_exact(&mut magic)
            .map_err(|error| format!("Unable to read index header: {error}"))?;
        if &magic != MAGIC {
            return Err("Invalid vector index magic".to_string());
        }
        let kind = read_string(&mut reader)?;
        if kind != expected_kind {
            return Err(format!(
                "Vector index kind mismatch: expected {expected_kind}, found {kind}"
            ));
        }
        let dim = read_u32(&mut reader)? as usize;
        if dim == 0 || dim > 16_384 {
            return Err(format!("Invalid vector index dimension: {dim}"));
        }
        let generation = read_i64(&mut reader)?;
        let scope_count = read_u32(&mut reader)? as usize;
        if scope_count > 1_000_000 {
            return Err("Corrupt scope count in index".to_string());
        }
        let mut scopes = HashMap::new();
        for _ in 0..scope_count {
            let scope_id = read_string(&mut reader)?;
            let list_count = read_u32(&mut reader)? as usize;
            if list_count > 1_000_000 {
                return Err("Corrupt list count in index".to_string());
            }
            let mut scope = ScopeIndex::default();
            for _ in 0..list_count {
                let centroid = read_vector(&mut reader, dim)?;
                let entry_count = read_u32(&mut reader)? as usize;
                if entry_count > 10_000_000 {
                    return Err("Corrupt entry count in index".to_string());
                }
                let mut entries = Vec::with_capacity(entry_count);
                for _ in 0..entry_count {
                    let id = read_string(&mut reader)?;
                    let vector = read_vector(&mut reader, dim)?;
                    entries.push(IndexEntry { id, vector });
                }
                scope.count += entries.len();
                scope.lists.push(IndexList { centroid, entries });
            }
            scopes.insert(scope_id, scope);
        }
        Ok(Self {
            kind,
            dim,
            generation,
            scopes,
            dirty: false,
        })
    }

    fn search(
        &self,
        scopes: &[String],
        query: &[f32],
        limit: usize,
        exhaustive: bool,
    ) -> Vec<Hit> {
        if query.len() != self.dim || limit == 0 {
            return Vec::new();
        }
        let query = normalize_vector(query);
        let mut hits = Vec::new();
        let configured_nprobe = std::env::var("IMMICH_ANN_NPROBE")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| *value > 0);
        for scope_id in scopes {
            let Some(scope) = self.scopes.get(scope_id) else {
                continue;
            };
            if scope.count == 0 || scope.lists.is_empty() {
                continue;
            }
            let scan_all = exhaustive
                || scope.lists.len() <= 1
                || scope.count <= 256;
            let selected: Vec<&IndexList> = if scan_all {
                scope.lists.iter().collect()
            } else {
                let nprobe = configured_nprobe.unwrap_or_else(|| {
                    ((scope.lists.len() as f64).sqrt() * 2.0).ceil() as usize
                });
                let mut ranked: Vec<(f32, &IndexList)> = scope
                    .lists
                    .iter()
                    .map(|list| (dot(&query, &list.centroid), list))
                    .collect();
                ranked.sort_by(|left, right| {
                    right
                        .0
                        .partial_cmp(&left.0)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                ranked
                    .into_iter()
                    .take(nprobe.clamp(1, scope.lists.len()))
                    .map(|(_, list)| list)
                    .collect()
            };
            for list in selected {
                for entry in &list.entries {
                    let distance = distance_from_normalized(&query, &entry.vector);
                    if distance.is_finite() {
                        hits.push(Hit {
                            id: entry.id.clone(),
                            distance,
                        });
                    }
                }
            }
        }
        hits.sort_by(|left, right| {
            left.distance
                .partial_cmp(&right.distance)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.id.cmp(&right.id))
        });
        hits.truncate(limit);
        hits
    }
}

impl ScopeIndex {
    fn find_nearest_list(&self, centroid: &[f32]) -> usize {
        let mut best_index = 0usize;
        let mut best_score = f32::NEG_INFINITY;
        for (index, list) in self.lists.iter().enumerate() {
            let score = dot(centroid, &list.centroid);
            if score > best_score {
                best_score = score;
                best_index = index;
            }
        }
        best_index
    }

    fn remove_id(&mut self, id: &str) -> bool {
        for list in &mut self.lists {
            let before = list.entries.len();
            list.entries.retain(|entry| entry.id != id);
            let removed = before - list.entries.len();
            if removed > 0 {
                self.count = self.count.saturating_sub(removed);
                let keep_empty = self.lists.len() == 1;
                self.lists.retain(|list| !list.entries.is_empty() || keep_empty);
                return true;
            }
        }
        false
    }

    fn add(&mut self, id: String, vector: Vec<f32>) {
        self.remove_id(&id);
        if self.lists.is_empty() {
            self.lists.push(IndexList {
                centroid: vector.clone(),
                entries: vec![IndexEntry {
                    id,
                    vector,
                }],
            });
            self.count += 1;
            return;
        }
        let list_index = self.find_nearest_list(&vector);
        self.lists[list_index].entries.push(IndexEntry {
            id,
            vector,
        });
        self.count += 1;
    }
}

fn train_scope(entries: Vec<IndexEntry>, dim: usize) -> ScopeIndex {
    let total = entries.len();
    if total == 0 {
        return ScopeIndex::default();
    }
    if total <= MAX_SCOPE_ENTRIES_FOR_LISTS {
        let mut sum = vec![0.0f32; dim];
        for entry in &entries {
            for (index, value) in entry.vector.iter().enumerate() {
                sum[index] += value;
            }
        }
        let centroid = normalize_vector(&sum);
        return ScopeIndex {
            count: total,
            lists: vec![IndexList {
                centroid,
                entries,
            }],
        };
    }
    let target_lists = ((total as f64).sqrt() / 2.0).round() as usize;
    let target_lists = target_lists.clamp(2, 64).min(total);
    let sample_size = total.min(2048);
    let sample: Vec<&IndexEntry> = (0..sample_size)
        .map(|index| &entries[index * total / sample_size])
        .collect();
    let mut centroids: Vec<Vec<f32>> = (0..target_lists)
        .map(|index| {
            let entry = sample[index * sample.len() / target_lists];
            entry.vector.clone()
        })
        .collect();
    for _ in 0..4 {
        let mut sums = vec![vec![0.0f32; dim]; target_lists];
        let mut counts = vec![0usize; target_lists];
        for entry in &sample {
            let mut best_index = 0usize;
            let mut best_score = f32::NEG_INFINITY;
            for (index, centroid) in centroids.iter().enumerate() {
                let score = dot(&entry.vector, centroid);
                if score > best_score {
                    best_score = score;
                    best_index = index;
                }
            }
            counts[best_index] += 1;
            for (index, value) in entry.vector.iter().enumerate() {
                sums[best_index][index] += value;
            }
        }
        for index in 0..target_lists {
            if counts[index] > 0 {
                centroids[index] = normalize_vector(&sums[index]);
            }
        }
    }
    let mut lists: Vec<IndexList> = centroids
        .into_iter()
        .map(|centroid| IndexList {
            centroid,
            entries: Vec::new(),
        })
        .collect();
    for entry in entries {
        let mut best_index = 0usize;
        let mut best_score = f32::NEG_INFINITY;
        for (index, list) in lists.iter().enumerate() {
            let score = dot(&entry.vector, &list.centroid);
            if score > best_score {
                best_score = score;
                best_index = index;
            }
        }
        lists[best_index].entries.push(entry);
    }
    let lists: Vec<IndexList> = lists
        .into_iter()
        .filter(|list| !list.entries.is_empty())
        .collect();
    let count = lists.iter().map(|list| list.entries.len()).sum();
    ScopeIndex { lists, count }
}

fn build_index(kind: &str, dim: usize, generation: i64, raw: Vec<(String, String, Vec<f32>)>) -> VectorIndex {
    let mut grouped: HashMap<String, Vec<IndexEntry>> = HashMap::new();
    for (id, scope, vector) in raw {
        if vector.len() != dim {
            continue;
        }
        grouped
            .entry(scope)
            .or_default()
            .push(IndexEntry {
                id,
                vector: normalize_vector(&vector),
            });
    }
    let mut scopes = HashMap::new();
    for (scope_id, entries) in grouped {
        scopes.insert(scope_id, train_scope(entries, dim));
    }
    VectorIndex {
        kind: kind.to_string(),
        dim,
        generation,
        scopes,
        dirty: false,
    }
}

async fn load_index_if_exists(
    state: &AppState,
    kind: &str,
) -> ApiResult<Option<Arc<RwLock<VectorIndex>>>> {
    let path = sidecar_path(state, kind);
    if let Some(index) = cached(&path) {
        return Ok(Some(index));
    }
    if !path.exists() {
        return Ok(None);
    }
    let path_clone = path.clone();
    let kind_owned = kind.to_string();
    let loaded = tokio::task::spawn_blocking(move || {
        VectorIndex::read_from_path(&path_clone, &kind_owned)
    })
    .await
    .map_err(|error| ApiError::Internal(error.to_string()))?;
    match loaded {
        Ok(index) => {
            let arc = Arc::new(RwLock::new(index));
            insert_cache(path, arc.clone());
            Ok(Some(arc))
        }
        Err(error) => {
            tracing::warn!("Unable to load vector index {kind}: {error}");
            let _ = fs::remove_file(&path);
            Ok(None)
        }
    }
}

pub async fn state_info(state: &AppState, kind: &str) -> ApiResult<(i64, i64, i64)> {
    let conn = state.db.connect().await?;
    state_info_conn(&conn, kind).await
}

async fn state_info_conn(conn: &Connection, kind: &str) -> ApiResult<(i64, i64, i64)> {
    let mut rows = conn
        .query(
            "SELECT generation, entryCount, builtGeneration FROM vector_index_state WHERE kind = ?1",
            vec![TursoValue::Text(kind.to_string())],
        )
        .await?;
    let result = match rows.next().await? {
        Some(row) => (
            crate::db::integer(&row, 0)?,
            crate::db::integer(&row, 1)?,
            crate::db::integer(&row, 2)?,
        ),
        None => (0, 0, 0),
    };
    Ok(result)
}

pub async fn record_change(conn: &Connection, kind: &str, delta: i64) -> ApiResult<i64> {
    let now = crate::auth::now_iso();
    let initial_count = delta.max(0);
    conn.execute(
        "INSERT INTO vector_index_state (kind, generation, updatedAt, entryCount, builtGeneration) VALUES (?1, 1, ?2, ?3, 0) ON CONFLICT(kind) DO UPDATE SET generation = generation + 1, updatedAt = excluded.updatedAt, entryCount = MAX(0, entryCount + ?4)",
        vec![
            TursoValue::Text(kind.to_string()),
            TursoValue::Text(now),
            TursoValue::Integer(initial_count),
            TursoValue::Integer(delta),
        ],
    )
    .await?;
    let mut rows = conn
        .query(
            "SELECT generation FROM vector_index_state WHERE kind = ?1",
            vec![TursoValue::Text(kind.to_string())],
        )
        .await?;
    let generation = match rows.next().await? {
        Some(row) => crate::db::integer(&row, 0)?,
        None => 0,
    };
    Ok(generation)
}

pub async fn reset_state(conn: &Connection, kind: &str, entry_count: i64) -> ApiResult<i64> {
    let now = crate::auth::now_iso();
    conn.execute(
        "INSERT INTO vector_index_state (kind, generation, updatedAt, entryCount, builtGeneration) VALUES (?1, 1, ?2, ?3, 0) ON CONFLICT(kind) DO UPDATE SET generation = generation + 1, updatedAt = excluded.updatedAt, entryCount = excluded.entryCount, builtGeneration = 0",
        vec![
            TursoValue::Text(kind.to_string()),
            TursoValue::Text(now),
            TursoValue::Integer(entry_count),
        ],
    )
    .await?;
    let mut rows = conn
        .query(
            "SELECT generation FROM vector_index_state WHERE kind = ?1",
            vec![TursoValue::Text(kind.to_string())],
        )
        .await?;
    let generation = match rows.next().await? {
        Some(row) => crate::db::integer(&row, 0)?,
        None => 0,
    };
    Ok(generation)
}

pub async fn invalidate(state: &AppState, kind: &str) -> ApiResult<()> {
    let path = sidecar_path(state, kind);
    remove_cache(&path);
    let result = tokio::fs::remove_file(&path).await;
    if let Err(error) = result {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("Unable to remove vector index {}: {error}", path.display());
        }
    }
    Ok(())
}

pub async fn reset_all(state: &AppState) -> ApiResult<()> {
    for kind in KINDS {
        invalidate(state, kind).await?;
    }
    Ok(())
}

pub async fn upsert(
    state: &AppState,
    kind: &str,
    id: &str,
    scope: &str,
    embedding: &[f32],
    generation: i64,
) -> ApiResult<()> {
    if embedding.is_empty() {
        return Ok(());
    }
    let Some(index) = load_index_if_exists(state, kind).await? else {
        return Ok(());
    };
    let dim_mismatch = {
        let mut index = match index.write() {
            Ok(index) => index,
            Err(_) => return Ok(()),
        };
        if index.dim != embedding.len() {
            true
        } else {
            index.generation = generation;
            let scope_index = index.scopes.entry(scope.to_string()).or_default();
            scope_index.add(id.to_string(), normalize_vector(embedding));
            index.dirty = true;
            false
        }
    };
    if dim_mismatch {
        invalidate(state, kind).await?;
    }
    Ok(())
}

pub async fn remove(state: &AppState, kind: &str, ids: &[String], generation: i64) -> ApiResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let Some(index) = load_index_if_exists(state, kind).await? else {
        return Ok(());
    };
    let mut index = match index.write() {
        Ok(index) => index,
        Err(_) => return Ok(()),
    };
    index.generation = generation;
    let mut changed = false;
    for id in ids {
        for scope in index.scopes.values_mut() {
            if scope.remove_id(id) {
                changed = true;
                break;
            }
        }
    }
    if changed {
        index.dirty = true;
    }
    Ok(())
}

pub async fn flush_dirty(state: &AppState) -> ApiResult<()> {
    let prefix = format!("{}.", state.config.database_path.display());
    let entries: Vec<(PathBuf, Arc<RwLock<VectorIndex>>)> = CACHE
        .lock()
        .map(|map| {
            map.iter()
                .filter(|(path, _)| path.to_string_lossy().starts_with(&prefix))
                .map(|(path, index)| (path.clone(), index.clone()))
                .collect()
        })
        .unwrap_or_default();
    for (path, index) in entries {
        let mut index = match index.write() {
            Ok(index) => index,
            Err(_) => continue,
        };
        if !index.dirty {
            continue;
        }
        match index.write_to_path(&path) {
            Ok(()) => index.dirty = false,
            Err(error) => tracing::warn!("Unable to persist vector index {}: {error}", path.display()),
        }
    }
    Ok(())
}

async fn load_db_entries(
    state: &AppState,
    kind: &str,
    dim: usize,
) -> ApiResult<(usize, Vec<(String, String, Vec<f32>)>)> {
    let conn = state.db.connect().await?;
    let sql = match kind {
        "smart_search" => "SELECT s.assetId, a.ownerId, s.embedding FROM smart_search s JOIN asset a ON a.id = s.assetId",
        "face_search" => "SELECT fs.faceId, u.clusterGroupId, fs.embedding FROM face_search fs JOIN asset_face af ON af.id = fs.faceId JOIN asset a ON a.id = af.assetId JOIN user u ON u.id = a.ownerId WHERE af.deletedAt IS NULL",
        _ => return Ok((dim, Vec::new())),
    };
    let mut rows = conn.query(sql, ()).await?;
    let mut entries = Vec::new();
    let mut detected_dim = dim;
    while let Some(row) = rows.next().await? {
        let id = crate::db::text(&row, 0)?;
        let scope = crate::db::text(&row, 1)?;
        let blob = match row.get_value(2)? {
            TursoValue::Blob(bytes) => bytes,
            _ => continue,
        };
        let vector = crate::ml::blob_to_embedding(&blob);
        if vector.is_empty() {
            continue;
        }
        if detected_dim == 0 {
            detected_dim = vector.len();
        }
        if vector.len() != detected_dim {
            continue;
        }
        entries.push((id, scope, vector));
    }
    Ok((detected_dim, entries))
}

pub async fn rebuild(state: &AppState, kind: &str) -> ApiResult<usize> {
    let conn = state.db.connect().await?;
    let (mut generation, _, _) = state_info_conn(&conn, kind).await?;
    if generation == 0 {
        generation = reset_state(&conn, kind, 0).await?;
    }
    drop(conn);
    let (dim, entries) = load_db_entries(state, kind, 0).await?;
    let index = build_index(kind, dim, generation, entries);
    let count = index.entry_count();
    let path = sidecar_path(state, kind);
    let path_clone = path.clone();
    let index_for_write = index;
    tokio::task::spawn_blocking(move || index_for_write.write_to_path(&path_clone))
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?
        .map_err(|error| ApiError::Internal(format!("Unable to write vector index: {error}")))?;
    let loaded = VectorIndex::read_from_path(&path, kind)
        .map_err(|error| ApiError::Internal(format!("Unable to reload vector index: {error}")))?;
    let arc = Arc::new(RwLock::new(loaded));
    insert_cache(path, arc);
    let conn = state.db.connect().await?;
    let now = crate::auth::now_iso();
    conn.execute(
        "UPDATE vector_index_state SET entryCount = ?1, builtGeneration = generation, updatedAt = ?2 WHERE kind = ?3",
        vec![
            TursoValue::Integer(count as i64),
            TursoValue::Text(now),
            TursoValue::Text(kind.to_string()),
        ],
    )
    .await?;
    Ok(count)
}

pub async fn search(
    state: &AppState,
    kind: &str,
    scopes: &[String],
    query: &[f32],
    limit: usize,
    exhaustive: bool,
) -> ApiResult<Option<Vec<Hit>>> {
    let (generation, entry_count, _) = state_info(state, kind).await?;
    if generation <= 0 || entry_count <= 0 {
        return Ok(None);
    }
    let Some(index) = load_index_if_exists(state, kind).await? else {
        return Ok(None);
    };
    let index = match index.read() {
        Ok(index) => index,
        Err(_) => return Ok(None),
    };
    if index.generation != generation {
        return Ok(None);
    }
    Ok(Some(index.search(scopes, query, limit, exhaustive)))
}

pub async fn indexed_count(
    state: &AppState,
    kind: &str,
    scopes: &[String],
) -> ApiResult<Option<usize>> {
    let (generation, entry_count, _) = state_info(state, kind).await?;
    if generation <= 0 || entry_count <= 0 {
        return Ok(None);
    }
    let Some(index) = load_index_if_exists(state, kind).await? else {
        return Ok(None);
    };
    let index = match index.read() {
        Ok(index) => index,
        Err(_) => return Ok(None),
    };
    if index.generation != generation {
        return Ok(None);
    }
    Ok(Some(index.scoped_entry_count(scopes)))
}

pub async fn needs_rebuild(state: &AppState, kind: &str) -> ApiResult<bool> {
    let conn = state.db.connect().await?;
    let (generation, entry_count, built_generation) = state_info_conn(&conn, kind).await?;
    let actual_count = match kind {
        "smart_search" => {
            let mut rows = conn.query("SELECT COUNT(*) FROM smart_search", ()).await?;
            match rows.next().await? {
                Some(row) => crate::db::integer(&row, 0)?,
                None => 0,
            }
        }
        "face_search" => {
            let sql = "SELECT COUNT(*) FROM face_search fs JOIN asset_face af ON af.id = fs.faceId WHERE af.deletedAt IS NULL";
            let mut rows = conn.query(sql, ()).await?;
            match rows.next().await? {
                Some(row) => crate::db::integer(&row, 0)?,
                None => 0,
            }
        }
        _ => 0,
    };
    if actual_count <= 0 {
        return Ok(false);
    }
    if generation == 0 || entry_count != actual_count || built_generation != generation {
        return Ok(true);
    }
    let path = sidecar_path(state, kind);
    Ok(!path.exists())
}

pub async fn parity_check(
    state: &AppState,
    kind: &str,
    queries: usize,
    k: usize,
) -> ApiResult<Value> {
    let (dim, entries) = load_db_entries(state, kind, 0).await?;
    if entries.is_empty() {
        return Ok(json!({
            "kind": kind,
            "entries": 0,
            "queries": 0,
            "k": k,
            "recall": 1.0,
        }));
    }
    let raw_for_index = entries.clone();
    let index = build_index(kind, dim, 1, raw_for_index);
    let entries_count = entries.len();
    let raw_for_exact = entries;
    let scopes: Vec<String> = index.scopes.keys().cloned().collect();
    let query_count = queries.max(1).min(raw_for_exact.len());
    let k = k.max(1);
    let mut recall_sum = 0.0f64;
    let mut ann_micros = 0u128;
    let mut exact_micros = 0u128;
    for query_index in 0..query_count {
        let query_vector = &raw_for_exact[query_index * raw_for_exact.len() / query_count].2;
        let start = Instant::now();
        let ann = index.search(&scopes, query_vector, k, false);
        ann_micros += start.elapsed().as_micros();
        let start = Instant::now();
        let exact = index.search(&scopes, query_vector, k, true);
        exact_micros += start.elapsed().as_micros();
        let ann_ids: std::collections::HashSet<&str> =
            ann.iter().map(|hit| hit.id.as_str()).collect();
        let overlap = exact
            .iter()
            .filter(|hit| ann_ids.contains(hit.id.as_str()))
            .count();
        recall_sum += overlap as f64 / exact.len().max(1) as f64;
    }
    Ok(json!({
        "kind": kind,
        "entries": entries_count,
        "queries": query_count,
        "k": k,
        "lists": index.scopes.get(scopes.first().map(String::as_str).unwrap_or("")).map(|scope| scope.lists.len()).unwrap_or(0),
        "scopes": scopes.len(),
        "recall": recall_sum / query_count as f64,
        "annAvgMs": ann_micros as f64 / query_count as f64 / 1000.0,
        "exactAvgMs": exact_micros as f64 / query_count as f64 / 1000.0,
        "entriesCount": index.entry_count(),
    }))
}

fn synthetic_vector(seed: &mut u64, dim: usize) -> Vec<f32> {
    let mut vector = Vec::with_capacity(dim);
    for _ in 0..dim {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        let value = ((*seed >> 40) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0;
        vector.push(value);
    }
    vector
}

pub fn synthetic_bench(kind: &str, count: usize, dim: usize, queries: usize, k: usize) -> Value {
    let count = count.max(1);
    let dim = dim.max(1);
    let mut seed = 0x9E3779B97F4A7C15u64;
    let entries: Vec<(String, String, Vec<f32>)> = (0..count)
        .map(|index| {
            (
                format!("entity-{index:08}"),
                format!("scope-{}", index % 4),
                synthetic_vector(&mut seed, dim),
            )
        })
        .collect();
    let build_start = Instant::now();
    let index = build_index(kind, dim, 1, entries.clone());
    let build_ms = build_start.elapsed().as_secs_f64() * 1000.0;
    let scopes: Vec<String> = index.scopes.keys().cloned().collect();
    let query_count = queries.max(1);
    let query_vectors: Vec<Vec<f32>> = (0..query_count)
        .map(|_| synthetic_vector(&mut seed, dim))
        .collect();
    let mut ann_micros = 0u128;
    let mut exact_micros = 0u128;
    let mut recall_sum = 0.0f64;
    for query in &query_vectors {
        let start = Instant::now();
        let ann = index.search(&scopes, query, k.max(1), false);
        ann_micros += start.elapsed().as_micros();
        let start = Instant::now();
        let exact = index.search(&scopes, query, k.max(1), true);
        exact_micros += start.elapsed().as_micros();
        let ann_ids: std::collections::HashSet<&str> =
            ann.iter().map(|hit| hit.id.as_str()).collect();
        let overlap = exact
            .iter()
            .filter(|hit| ann_ids.contains(hit.id.as_str()))
            .count();
        recall_sum += overlap as f64 / exact.len().max(1) as f64;
    }
    json!({
        "kind": kind,
        "entries": count,
        "dim": dim,
        "vectorBytes": count.saturating_mul(dim).saturating_mul(4),
        "scopes": scopes.len(),
        "lists": index.scopes.values().map(|scope| scope.lists.len()).sum::<usize>(),
        "buildMs": build_ms,
        "queries": query_count,
        "k": k.max(1),
        "recall": recall_sum / query_count as f64,
        "annAvgMs": ann_micros as f64 / query_count as f64 / 1000.0,
        "exactAvgMs": exact_micros as f64 / query_count as f64 / 1000.0,
    })
}

pub async fn flush_loop(state: AppState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        if let Err(error) = flush_dirty(&state).await {
            tracing::warn!("vector index flush failed: {}", error.message());
        }
    }
}

pub async fn maintain_loop(state: AppState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        for kind in KINDS {
            match needs_rebuild(&state, kind).await {
                Ok(true) => {
                    if let Err(error) = crate::jobs::enqueue_if_absent(
                        &state,
                        "search",
                        "VectorIndexRebuild",
                        json!({ "kind": kind }),
                    )
                    .await
                    {
                        tracing::warn!("unable to enqueue vector index rebuild: {}", error.message());
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!("vector index maintenance check failed: {}", error.message());
                }
            }
        }
    }
}
