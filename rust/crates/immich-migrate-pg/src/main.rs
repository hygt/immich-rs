use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use futures_util::TryStreamExt;
use serde_json::json;
use sqlx::postgres::{PgPoolOptions, PgRow};
use sqlx::{PgConnection, Row};
use turso::{Builder as TursoBuilder, Connection as TursoConnection, Value as TursoValue};

const SCHEMA: &str = include_str!("../../immich-server/schema.sql");

const TABLES: &[&str] = &[
    "cluster_group",
    "user",
    "user_metadata",
    "session",
    "session_sync_checkpoint",
    "api_key",
    "system_metadata",
    "version_history",
    "library",
    "asset",
    "asset_exif",
    "asset_job_status",
    "asset_file",
    "asset_metadata",
    "asset_keyframe",
    "asset_face",
    "person_group",
    "person",
    "album",
    "album_asset",
    "album_user",
    "tag",
    "tag_asset",
    "tag_closure",
    "stack",
    "shared_link",
    "shared_link_asset",
    "partner",
    "face_search",
    "smart_search",
    "integrity_report",
    "asset_upload",
];

struct Args {
    dry_run: bool,
    verify_only: bool,
    reset: bool,
    resume: bool,
    json_output: bool,
    sqlite_path: PathBuf,
    pg_url: String,
    tables: Vec<String>,
    report_path: Option<PathBuf>,
    media_root: Option<PathBuf>,
}

struct TargetColumn {
    name: String,
    decl_type: String,
    notnull: bool,
    has_default: bool,
}

struct SourceColumn {
    name: String,
    udt: String,
}

struct Binding {
    target_name: String,
    target_decl: String,
    source_udt: String,
    synthesized: bool,
    source_select_index: Option<usize>,
}

struct TablePlan {
    table: String,
    source_columns: Vec<SourceColumn>,
    target_columns: Vec<TargetColumn>,
    bindings: Vec<Binding>,
    synthesized_columns: Vec<String>,
    omitted_source_columns: Vec<String>,
    select_sql: String,
    insert_sql: String,
}

#[derive(Default)]
struct TableReport {
    table: String,
    source_rows: Option<i64>,
    migrated_rows: Option<i64>,
    target_rows: Option<i64>,
    blob_source_bytes: Option<i64>,
    blob_target_bytes: Option<i64>,
    omitted_source_columns: Vec<String>,
    synthesized_columns: Vec<String>,
    status: String,
    message: Option<String>,
}

fn usage() -> String {
    [
        "Usage: immich-migrate-pg [options]",
        "",
        "Options:",
        "  --dry-run             Validate mapping and print the migration plan without writing",
        "  --verify-only         Compare row counts/metadata between Postgres and existing Turso DB",
        "  --reset               Clear migrated tables in the target Turso DB before migrating",
        "  --resume              Skip matching tables and resume from the first changed table",
        "  --media-root <path>   Media root for verifying migrated /data paths exist on disk",
        "  --sqlite <path>       Target Turso/SQLite database path (default: IMMICH_DATABASE_PATH or ./immich.db)",
        "  --pg-url <url>        Postgres connection URL (default: DB_URL or DB_* env vars)",
        "  --tables <a,b>        Limit migration to specific tables",
        "  --json                Print the verification report as JSON",
        "  --report-json <path>  Also write the JSON report to a file",
        "  --help                Show this help",
        "",
        "Postgres env vars: DB_URL, DB_HOST/DB_HOSTNAME, DB_PORT, DB_USERNAME, DB_PASSWORD, DB_DATABASE_NAME",
    ]
    .join("\n")
}

fn parse_args() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let mut dry_run = false;
    let mut verify_only = false;
    let mut reset = false;
    let mut resume = false;
    let mut json_output = false;
    let mut sqlite_path = std::env::var("IMMICH_DATABASE_PATH")
        .or_else(|_| std::env::var("DB_DATABASE_PATH"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./immich.db"));
    let mut pg_url = std::env::var("DB_URL").unwrap_or_else(|_| String::new());
    let mut tables: Vec<String> = Vec::new();
    let mut report_path = None;
    let mut media_root = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "--verify-only" | "--verify" => verify_only = true,
            "--reset" | "--overwrite" => reset = true,
            "--resume" => resume = true,
            "--media-root" => {
                media_root = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--media-root requires a path".to_string())?,
                ));
            }
            "--json" => json_output = true,
            "--sqlite" => {
                sqlite_path = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--sqlite requires a path".to_string())?,
                );
            }
            "--pg-url" => {
                pg_url = args
                    .next()
                    .ok_or_else(|| "--pg-url requires a URL".to_string())?;
            }
            "--tables" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--tables requires a comma-separated list".to_string())?;
                for table in value.split(',') {
                    let table = table.trim();
                    if table.is_empty() {
                        continue;
                    }
                    if !TABLES.contains(&table) {
                        return Err(format!("Unknown table in --tables: {table}"));
                    }
                    tables.push(table.to_string());
                }
            }
            "--report-json" => {
                report_path = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--report-json requires a path".to_string())?,
                ));
            }
            "--help" | "-h" => {
                print!("{}", usage());
                std::process::exit(0);
            }
            other => return Err(format!("Unknown argument: {other}\n\n{}", usage())),
        }
    }
    if dry_run && verify_only {
        return Err("--dry-run and --verify-only cannot be combined".to_string());
    }
    if resume && (reset || verify_only || dry_run) {
        return Err("--resume can only be combined with a normal migration".to_string());
    }
    if pg_url.is_empty() {
        pg_url = build_pg_url();
    }
    if !pg_url.contains("sslmode=") {
        let separator = if pg_url.contains('?') { '&' } else { '?' };
        let scheme = pg_url.split("://").next().unwrap_or("");
        if scheme == "postgres" || scheme == "postgresql" {
            pg_url.push(separator);
            pg_url.push_str("sslmode=disable");
        }
    }
    Ok(Args {
        dry_run,
        verify_only,
        reset,
        resume,
        json_output,
        sqlite_path,
        pg_url,
        tables,
        report_path,
        media_root,
    })
}

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn build_pg_url() -> String {
    let host = std::env::var("DB_HOST")
        .or_else(|_| std::env::var("DB_HOSTNAME"))
        .unwrap_or_else(|_| "localhost".to_string());
    let port = std::env::var("DB_PORT").unwrap_or_else(|_| "5432".to_string());
    let username = std::env::var("DB_USERNAME").unwrap_or_else(|_| "postgres".to_string());
    let password = std::env::var("DB_PASSWORD").unwrap_or_else(|_| "postgres".to_string());
    let database =
        std::env::var("DB_DATABASE_NAME").unwrap_or_else(|_| "immich".to_string());
    format!(
        "postgres://{}:{}@{}:{}/{}",
        percent_encode(&username),
        percent_encode(&password),
        host,
        port,
        percent_encode(&database)
    )
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn cell_text(value: TursoValue) -> Option<String> {
    match value {
        TursoValue::Text(text) => Some(text),
        _ => None,
    }
}

fn cell_i64(value: TursoValue) -> i64 {
    match value {
        TursoValue::Integer(value) => value,
        TursoValue::Real(value) => value as i64,
        _ => 0,
    }
}

async fn load_target_columns(
    conn: &TursoConnection,
    table: &str,
) -> Result<Vec<TargetColumn>, String> {
    let mut rows = conn
        .query(format!("PRAGMA table_info({})", quote_ident(table)), ())
        .await
        .map_err(|error| format!("PRAGMA table_info failed for {table}: {error}"))?;
    let mut columns = Vec::new();
    while let Some(row) = rows
        .next()
        .await
        .map_err(|error| format!("PRAGMA table_info row failed for {table}: {error}"))?
    {
        let name = cell_text(row.get_value(1).map_err(|error| error.to_string())?)
            .ok_or_else(|| format!("Missing column name for {table}"))?;
        let decl_type =
            cell_text(row.get_value(2).map_err(|error| error.to_string())?).unwrap_or_default();
        let notnull = cell_i64(row.get_value(3).map_err(|error| error.to_string())?) != 0;
        let default_value = row.get_value(4).map_err(|error| error.to_string())?;
        let has_default = !matches!(default_value, TursoValue::Null);
        columns.push(TargetColumn {
            name,
            decl_type: decl_type.to_ascii_uppercase(),
            notnull,
            has_default,
        });
    }
    Ok(columns)
}

async fn load_source_columns(
    conn: &mut PgConnection,
    table: &str,
) -> Result<Vec<SourceColumn>, String> {
    let exists: Option<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'public' AND table_name = $1 AND table_type = 'BASE TABLE'",
    )
    .bind(table)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|error| format!("Failed to check source table {table}: {error}"))?
    .flatten();
    if exists.is_none() {
        return Err(format!("Source table public.\"{table}\" not found in Postgres"));
    }
    let rows = sqlx::query(
        "SELECT column_name::text, udt_name::text FROM information_schema.columns WHERE table_schema = 'public' AND table_name = $1 ORDER BY ordinal_position",
    )
    .bind(table)
    .fetch_all(&mut *conn)
    .await
    .map_err(|error| format!("Failed to read columns for {table}: {error}"))?;
    let mut columns = Vec::new();
    for row in rows {
        columns.push(SourceColumn {
            name: row
                .try_get::<String, _>(0)
                .map_err(|error| error.to_string())?,
            udt: row
                .try_get::<String, _>(1)
                .map_err(|error| error.to_string())?,
        });
    }
    Ok(columns)
}

fn select_expression(column: &SourceColumn) -> String {
    let ident = quote_ident(&column.name);
    match column.udt.as_str() {
        "bytea" => format!("encode({ident}, 'hex')"),
        "timestamptz" => format!(
            "to_char({ident} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
        ),
        "timestamp" => format!("to_char({ident}, 'YYYY-MM-DD\"T\"HH24:MI:SS.US')"),
        udt if udt.starts_with('_') => {
            format!("CASE WHEN {ident} IS NULL THEN NULL ELSE to_json({ident})::text END")
        }
        _ => format!("{ident}::text"),
    }
}

fn synthesize_table_column(table: &str, column: &str) -> Option<&'static str> {
    match (table, column) {
        ("asset_upload", "updatedAt") => Some("createdAt"),
        ("asset_upload", "updateId") => Some("__uuid"),
        _ => None,
    }
}

fn build_plan(
    table: &str,
    source_columns: Vec<SourceColumn>,
    target_columns: Vec<TargetColumn>,
) -> Result<TablePlan, String> {
    let source_index: HashMap<&str, usize> = source_columns
        .iter()
        .enumerate()
        .map(|(index, column)| (column.name.as_str(), index))
        .collect();
    let target_names: BTreeSet<&str> = target_columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    let mut insert_columns = Vec::new();
    let mut select_parts: Vec<String> = Vec::new();
    let mut bindings = Vec::new();
    let mut synthesized_columns = Vec::new();
    for target in &target_columns {
        if let Some(&source_idx) = source_index.get(target.name.as_str()) {
            let source = &source_columns[source_idx];
            let select_index = select_parts.len();
            select_parts.push(format!(
                "{} AS {}",
                select_expression(source),
                quote_ident(&target.name)
            ));
            insert_columns.push(target.name.clone());
            bindings.push(Binding {
                target_name: target.name.clone(),
                target_decl: target.decl_type.clone(),
                source_udt: source.udt.clone(),
                synthesized: false,
                source_select_index: Some(select_index),
            });
        } else if let Some(source) = synthesize_table_column(table, &target.name) {
            synthesized_columns.push(target.name.clone());
            insert_columns.push(target.name.clone());
            if source == "__uuid" {
                bindings.push(Binding {
                    target_name: target.name.clone(),
                    target_decl: target.decl_type.clone(),
                    source_udt: "text".to_string(),
                    synthesized: true,
                    source_select_index: None,
                });
            } else if let Some(&source_idx) = source_index.get(source) {
                let source_column = &source_columns[source_idx];
                let select_index = select_parts.len();
                select_parts.push(format!(
                    "{} AS {}",
                    select_expression(source_column),
                    quote_ident(&target.name)
                ));
                bindings.push(Binding {
                    target_name: target.name.clone(),
                    target_decl: target.decl_type.clone(),
                    source_udt: source_column.udt.clone(),
                    synthesized: true,
                    source_select_index: Some(select_index),
                });
            } else {
                return Err(format!(
                    "Cannot synthesize {table}.{} from missing source column {source}",
                    target.name
                ));
            }
        } else if target.notnull && !target.has_default {
            return Err(format!(
                "Target column {table}.{} is required but has no source column and no default",
                target.name
            ));
        }
    }
    let omitted_source_columns = source_columns
        .iter()
        .filter(|column| !target_names.contains(column.name.as_str()))
        .map(|column| column.name.clone())
        .collect();
    if insert_columns.is_empty() {
        return Err(format!("No columns to migrate for table {table}"));
    }
    if select_parts.is_empty() {
        return Err(format!("No source expressions selected for table {table}"));
    }
    let placeholders = (1..=insert_columns.len())
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let insert_sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        quote_ident(table),
        insert_columns
            .iter()
            .map(|name| quote_ident(name))
            .collect::<Vec<_>>()
            .join(", "),
        placeholders
    );
    let select_sql = format!(
        "SELECT {} FROM public.{}",
        select_parts.join(", "),
        quote_ident(table)
    );
    Ok(TablePlan {
        table: table.to_string(),
        source_columns,
        target_columns,
        bindings,
        synthesized_columns,
        omitted_source_columns,
        select_sql,
        insert_sql,
    })
}

fn parse_bool(raw: &str) -> Result<bool, String> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "t" | "1" | "yes" | "y" | "on" => Ok(true),
        "false" | "f" | "0" | "no" | "n" | "off" => Ok(false),
        other => Err(format!("Invalid boolean value: {other}")),
    }
}

fn parse_vector(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim().trim_start_matches('[').trim_end_matches(']');
    let mut bytes = Vec::new();
    if trimmed.trim().is_empty() {
        return Ok(bytes);
    }
    for part in trimmed.split(',') {
        let value = part
            .trim()
            .parse::<f32>()
            .map_err(|error| format!("Invalid vector component {part:?}: {error}"))?;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    Ok(bytes)
}

fn convert_value(
    target: &TargetColumn,
    source_udt: &str,
    raw: Option<String>,
    synthesized_source: bool,
) -> Result<TursoValue, String> {
    let Some(raw) = raw else {
        return Ok(TursoValue::Null);
    };
    if synthesized_source {
        return Ok(TursoValue::Text(raw));
    }
    if source_udt == "vector" || source_udt == "halfvec" || (target.name == "embedding" && raw.trim_start().starts_with('[')) {
        return Ok(TursoValue::Blob(parse_vector(&raw)?));
    }
    if source_udt == "bytea" {
        let bytes = hex::decode(raw.trim()).map_err(|error| {
            format!(
                "Invalid bytea hex for {}.{}: {error}",
                target.name, target.decl_type
            )
        })?;
        return Ok(TursoValue::Blob(bytes));
    }
    match target.decl_type.as_str() {
        "INTEGER" | "INT" | "BIGINT" | "SMALLINT" | "TINYINT" => {
            if source_udt == "bool" {
                Ok(TursoValue::Integer(i64::from(parse_bool(&raw)?)))
            } else {
                let value = raw
                    .trim()
                    .parse::<i64>()
                    .map_err(|error| format!("Invalid integer {raw:?} for {}: {error}", target.name))?;
                Ok(TursoValue::Integer(value))
            }
        }
        "REAL" | "DOUBLE" | "DOUBLE PRECISION" | "FLOAT" | "NUMERIC" => {
            let value = raw
                .trim()
                .parse::<f64>()
                .map_err(|error| format!("Invalid float {raw:?} for {}: {error}", target.name))?;
            Ok(TursoValue::Real(value))
        }
        "BLOB" => {
            let bytes = hex::decode(raw.trim())
                .map_err(|error| format!("Invalid blob hex for {}: {error}", target.name))?;
            Ok(TursoValue::Blob(bytes))
        }
        _ => Ok(TursoValue::Text(raw)),
    }
}

fn build_row_params(plan: &TablePlan, row: &PgRow) -> Result<Vec<TursoValue>, String> {
    let mut params = Vec::with_capacity(plan.bindings.len());
    for binding in &plan.bindings {
        let raw = match binding.source_select_index {
            Some(select_index) => row
                .try_get::<Option<String>, _>(select_index)
                .map_err(|error| {
                    format!(
                        "Failed to read source value for {}.{} at select index {select_index}: {error}",
                        plan.table, binding.target_name
                    )
                })?,
            None => Some(uuid::Uuid::new_v4().to_string()),
        };
        let target = TargetColumn {
            name: binding.target_name.clone(),
            decl_type: binding.target_decl.clone(),
            notnull: false,
            has_default: false,
        };
        params.push(convert_value(
            &target,
            &binding.source_udt,
            raw,
            binding.synthesized,
        )?);
    }
    Ok(params)
}

async fn source_count(conn: &mut PgConnection, table: &str) -> Result<i64, String> {
    let sql = format!("SELECT COUNT(*) FROM public.{}", quote_ident(table));
    sqlx::query_scalar::<_, i64>(&sql)
        .fetch_one(&mut *conn)
        .await
        .map_err(|error| format!("Count failed for source table {table}: {error}"))
}

async fn target_count(conn: &TursoConnection, table: &str) -> Result<i64, String> {
    let mut rows = conn
        .query(format!("SELECT COUNT(*) FROM {}", quote_ident(table)), ())
        .await
        .map_err(|error| format!("Count failed for target table {table}: {error}"))?;
    let row = rows
        .next()
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Count query returned no rows for {table}"))?;
    Ok(match row.get_value(0).map_err(|error| error.to_string())? {
        TursoValue::Integer(value) => value,
        TursoValue::Real(value) => value as i64,
        _ => 0,
    })
}

async fn target_count_for_option(
    conn: &TursoConnection,
    table: &str,
) -> Result<Option<i64>, String> {
    let mut rows = conn
        .query(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name = ?1",
            vec![TursoValue::Text(table.to_string())],
        )
        .await
        .map_err(|error| error.to_string())?;
    let row = rows.next().await.map_err(|error| error.to_string())?;
    let exists = match row {
        Some(row) => match row.get_value(0).map_err(|error| error.to_string())? {
            TursoValue::Integer(value) => value > 0,
            TursoValue::Real(value) => value > 0.0,
            _ => false,
        },
        None => false,
    };
    if !exists {
        return Ok(None);
    }
    Ok(Some(target_count(conn, table).await?))
}

async fn blob_totals(
    pg: &mut PgConnection,
    turso: &TursoConnection,
    plan: &TablePlan,
) -> Result<(Option<i64>, Option<i64>), String> {
    let bytea_columns: Vec<&SourceColumn> = plan
        .source_columns
        .iter()
        .filter(|column| {
            column.udt == "bytea"
                && plan
                    .target_columns
                    .iter()
                    .any(|target| target.name == column.name)
        })
        .collect();
    if bytea_columns.is_empty() {
        return Ok((None, None));
    }
    let source_sql = format!(
        "SELECT {} FROM public.{}",
        bytea_columns
            .iter()
            .map(|column| format!(
                "COALESCE(SUM(octet_length({})), 0)::bigint",
                quote_ident(&column.name)
            ))
            .collect::<Vec<_>>()
            .join(" + "),
        quote_ident(&plan.table)
    );
    let source_total: i64 = sqlx::query_scalar(&source_sql)
        .fetch_one(&mut *pg)
        .await
        .map_err(|error| format!("Blob total failed for source table {}: {error}", plan.table))?;
    let target_sql = format!(
        "SELECT {} FROM {}",
        bytea_columns
            .iter()
            .map(|column| format!(
                "COALESCE(SUM(length({})), 0)",
                quote_ident(&column.name)
            ))
            .collect::<Vec<_>>()
            .join(" + "),
        quote_ident(&plan.table)
    );
    let mut rows = turso
        .query(target_sql, ())
        .await
        .map_err(|error| format!("Blob total failed for target table {}: {error}", plan.table))?;
    let row = rows
        .next()
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Blob total query returned no rows for {}", plan.table))?;
    let target_total = match row.get_value(0).map_err(|error| error.to_string())? {
        TursoValue::Integer(value) => value,
        TursoValue::Real(value) => value as i64,
        _ => 0,
    };
    Ok((Some(source_total), Some(target_total)))
}

async fn list_source_tables(conn: &mut PgConnection) -> Result<Vec<String>, String> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY table_name",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|error| format!("Failed to list source tables: {error}"))?;
    Ok(rows)
}

async fn foreign_key_violations(conn: &TursoConnection) -> Result<Vec<String>, String> {
    let mut rows = conn
        .query("PRAGMA foreign_key_check", ())
        .await
        .map_err(|error| format!("foreign_key_check failed: {error}"))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(|error| error.to_string())? {
        let table = cell_text(row.get_value(0).map_err(|error| error.to_string())?)
            .unwrap_or_else(|| "?".to_string());
        let rowid = cell_i64(row.get_value(1).map_err(|error| error.to_string())?);
        let parent = cell_text(row.get_value(2).map_err(|error| error.to_string())?)
            .unwrap_or_else(|| "?".to_string());
        let fkid = cell_i64(row.get_value(3).map_err(|error| error.to_string())?);
        out.push(format!(
            "table={table} rowid={rowid} parent={parent} foreign_key={fkid}"
        ));
    }
    Ok(out)
}

async fn target_embedding_issues(conn: &TursoConnection, table: &str) -> Result<i64, String> {
    let mut rows = conn
        .query(
            format!(
                "SELECT COUNT(*) FROM {} WHERE embedding IS NULL OR length(embedding) != 2048",
                quote_ident(table)
            ),
            (),
        )
        .await
        .map_err(|error| error.to_string())?;
    let row = rows
        .next()
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Embedding check failed for {table}"))?;
    Ok(match row.get_value(0).map_err(|error| error.to_string())? {
        TursoValue::Integer(value) => value,
        _ => 0,
    })
}

async fn open_turso(path: &str) -> Result<TursoConnection, String> {
    let database = TursoBuilder::new_local(path)
        .experimental_multiprocess_wal(true)
        .build()
        .await
        .map_err(|error| format!("Failed to open Turso database {path}: {error}"))?;
    let conn = database
        .connect()
        .map_err(|error| format!("Failed to connect to Turso database {path}: {error}"))?;
    conn.execute_batch("PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = OFF;")
        .await
        .map_err(|error| error.to_string())?;
    conn.execute_batch(SCHEMA)
        .await
        .map_err(|error| format!("Failed to initialize target schema: {error}"))?;
    conn.execute_batch("PRAGMA foreign_keys = OFF;")
        .await
        .map_err(|error| error.to_string())?;
    Ok(conn)
}

async fn verification_summary(
    conn: &TursoConnection,
    media_root: Option<&PathBuf>,
) -> Result<serde_json::Value, String> {
    let mut rows = conn
        .query(
            "SELECT id, originalPath, checksum FROM asset",
            (),
        )
        .await
        .map_err(|error| error.to_string())?;
    let mut asset_count = 0i64;
    let mut logical_data_paths = 0i64;
    let mut non_logical_paths = 0i64;
    let mut media_checked = 0i64;
    let mut media_missing = 0i64;
    let mut missing_samples: Vec<String> = Vec::new();
    let mut invalid_checksums = 0i64;
    while let Some(row) = rows
        .next()
        .await
        .map_err(|error| error.to_string())?
    {
        asset_count += 1;
        let _id = cell_text(row.get_value(0).map_err(|error| error.to_string())?);
        let original_path = cell_text(row.get_value(1).map_err(|error| error.to_string())?)
            .unwrap_or_default();
        if original_path.starts_with("/data/") {
            logical_data_paths += 1;
        } else {
            non_logical_paths += 1;
        }
        match row.get_value(2).map_err(|error| error.to_string())? {
            TursoValue::Blob(bytes) if bytes.len() == 20 => {}
            _ => invalid_checksums += 1,
        }
        if let Some(root) = media_root {
            media_checked += 1;
            let candidate = if original_path.starts_with("/data/") {
                root.join(original_path.trim_start_matches("/data/"))
            } else {
                PathBuf::from(&original_path)
            };
            if !candidate.exists() {
                media_missing += 1;
                if missing_samples.len() < 10 {
                    missing_samples.push(original_path);
                }
            }
        }
    }
    let mut gps_rows = conn
        .query(
            "SELECT latitude, longitude, city, state, country FROM asset_exif WHERE latitude IS NOT NULL OR longitude IS NOT NULL",
            (),
        )
        .await
        .map_err(|error| error.to_string())?;
    let mut gps_total = 0i64;
    let mut gps_valid = 0i64;
    let mut gps_invalid = 0i64;
    let mut gps_geocoded = 0i64;
    while let Some(row) = gps_rows
        .next()
        .await
        .map_err(|error| error.to_string())?
    {
        gps_total += 1;
        let latitude = match row.get_value(0).map_err(|error| error.to_string())? {
            TursoValue::Real(value) => Some(value),
            TursoValue::Integer(value) => Some(value as f64),
            _ => None,
        };
        let longitude = match row.get_value(1).map_err(|error| error.to_string())? {
            TursoValue::Real(value) => Some(value),
            TursoValue::Integer(value) => Some(value as f64),
            _ => None,
        };
        let valid = match (latitude, longitude) {
            (Some(lat), Some(lon)) => (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon),
            _ => false,
        };
        if valid {
            gps_valid += 1;
        } else {
            gps_invalid += 1;
        }
        if cell_text(row.get_value(2).map_err(|error| error.to_string())?).is_some()
            || cell_text(row.get_value(3).map_err(|error| error.to_string())?).is_some()
            || cell_text(row.get_value(4).map_err(|error| error.to_string())?).is_some()
        {
            gps_geocoded += 1;
        }
    }
    Ok(json!({
        "media": {
            "checked": media_checked,
            "missing": media_missing,
            "missingSample": missing_samples,
            "logicalDataPaths": logical_data_paths,
            "nonLogicalPaths": non_logical_paths,
        },
        "gps": {
            "total": gps_total,
            "valid": gps_valid,
            "invalid": gps_invalid,
            "geocoded": gps_geocoded,
        },
        "assetChecksums": {
            "total": asset_count,
            "invalidLength": invalid_checksums,
        },
    }))
}

async fn run() -> Result<i32, String> {
    let args = parse_args()?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&args.pg_url)
        .await
        .map_err(|error| format!("Failed to connect to Postgres: {error}"))?;
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("Failed to start Postgres transaction: {error}"))?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
    let pg = &mut *tx;

    let selected: Vec<String> = if args.tables.is_empty() {
        TABLES.iter().map(|table| table.to_string()).collect()
    } else {
        args.tables.clone()
    };

    let target_path = if args.dry_run && !args.sqlite_path.exists() {
        ":memory:".to_string()
    } else {
        if !args.verify_only {
            if let Some(parent) = args.sqlite_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).map_err(|error| {
                        format!(
                            "Failed to create database directory {}: {error}",
                            parent.display()
                        )
                    })?;
                }
            }
        }
        args.sqlite_path.to_string_lossy().to_string()
    };
    let turso = open_turso(&target_path).await?;

    if args.reset && !args.dry_run && !args.verify_only {
        turso
            .execute("BEGIN", ())
            .await
            .map_err(|error| error.to_string())?;
        for table in TABLES {
            turso
                .execute(format!("DELETE FROM {}", quote_ident(table)), ())
                .await
                .map_err(|error| format!("Failed to reset table {table}: {error}"))?;
        }
        turso
            .execute("COMMIT", ())
            .await
            .map_err(|error| error.to_string())?;
    }

    let all_source_tables = list_source_tables(&mut *pg).await?;
    let skipped_source_tables: Vec<String> = all_source_tables
        .into_iter()
        .filter(|table| !TABLES.contains(&table.as_str()))
        .collect();

    let mut plans = Vec::new();
    let mut reports = Vec::new();
    let mut failures = Vec::new();
    if !args.verify_only {
        let mut existing_target_counts = BTreeMap::new();
        for table in &selected {
            if let Some(count) = target_count_for_option(&turso, table).await? {
                if count > 0 {
                    existing_target_counts.insert(table.clone(), count);
                }
            }
        }
        if !args.reset && !args.resume && !existing_target_counts.is_empty() {
            return Err(format!(
                "Target database {} is not empty ({}). Re-run with --reset to replace existing data, --resume to continue, or use an empty database path.",
                args.sqlite_path.display(),
                existing_target_counts
                    .iter()
                    .map(|(table, count)| format!("{table}={count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    for table in &selected {
        match load_source_columns(&mut *pg, table).await {
            Ok(source_columns) => {
                let target_columns = load_target_columns(&turso, table).await?;
                match build_plan(table, source_columns, target_columns) {
                    Ok(plan) => plans.push(plan),
                    Err(error) => failures.push(error),
                }
            }
            Err(error) => failures.push(error),
        }
    }
    if !failures.is_empty() {
        return Err(format!("Migration plan failed:\n  - {}", failures.join("\n  - ")));
    }

    if args.verify_only {
        for plan in &plans {
            let source_rows = source_count(&mut *pg, &plan.table).await?;
            let target_rows = target_count(&turso, &plan.table).await?;
            let (blob_source_bytes, blob_target_bytes) =
                blob_totals(&mut *pg, &turso, plan).await?;
            let status = if source_rows == target_rows {
                "ok".to_string()
            } else {
                "mismatch".to_string()
            };
            reports.push(TableReport {
                table: plan.table.clone(),
                source_rows: Some(source_rows),
                migrated_rows: None,
                target_rows: Some(target_rows),
                blob_source_bytes,
                blob_target_bytes,
                omitted_source_columns: plan.omitted_source_columns.clone(),
                synthesized_columns: plan.synthesized_columns.clone(),
                status,
                message: None,
            });
        }
    } else if args.dry_run {
        for plan in &plans {
            let source_rows = source_count(&mut *pg, &plan.table).await?;
            reports.push(TableReport {
                table: plan.table.clone(),
                source_rows: Some(source_rows),
                migrated_rows: None,
                target_rows: None,
                blob_source_bytes: None,
                blob_target_bytes: None,
                omitted_source_columns: plan.omitted_source_columns.clone(),
                synthesized_columns: plan.synthesized_columns.clone(),
                status: "planned".to_string(),
                message: None,
            });
        }
    } else {
        let resume_start = if args.resume {
            let mut start = plans.len();
            for (index, plan) in plans.iter().enumerate() {
                let source_rows = source_count(&mut *pg, &plan.table).await?;
                let target_rows = target_count(&turso, &plan.table).await?;
                let (blob_source, blob_target) = blob_totals(&mut *pg, &turso, plan).await?;
                let blob_mismatch = match (blob_source, blob_target) {
                    (Some(left), Some(right)) => left != right,
                    _ => false,
                };
                let embedding_bad = if matches!(plan.table.as_str(), "smart_search" | "face_search") {
                    target_embedding_issues(&turso, &plan.table).await? > 0
                } else {
                    false
                };
                if source_rows != target_rows || blob_mismatch || embedding_bad {
                    start = index;
                    break;
                }
            }
            Some(start)
        } else {
            None
        };
        turso
            .execute("BEGIN IMMEDIATE", ())
            .await
            .map_err(|error| format!("Failed to begin target transaction: {error}"))?;
        let mut migrate_result: Result<(), String> = Ok(());
        for (plan_index, plan) in plans.iter().enumerate() {
            if let Some(start) = resume_start {
                if plan_index < start {
                    let source_rows = source_count(&mut *pg, &plan.table).await?;
                    let target_rows = target_count(&turso, &plan.table).await?;
                    reports.push(TableReport {
                        table: plan.table.clone(),
                        source_rows: Some(source_rows),
                        migrated_rows: None,
                        target_rows: Some(target_rows),
                        blob_source_bytes: None,
                        blob_target_bytes: None,
                        omitted_source_columns: plan.omitted_source_columns.clone(),
                        synthesized_columns: plan.synthesized_columns.clone(),
                        status: "skipped".to_string(),
                        message: Some("resume: target table already matches source".to_string()),
                    });
                    continue;
                }
                turso
                    .execute(format!("DELETE FROM {}", quote_ident(&plan.table)), ())
                    .await
                    .map_err(|error| format!("Failed to clear table {} for resume: {error}", plan.table))?;
            }
            let source_rows = source_count(&mut *pg, &plan.table).await?;
            let mut migrated_rows = 0i64;
            let mut stream = sqlx::query(&plan.select_sql).fetch(&mut *pg);
            loop {
                let row = match stream.try_next().await {
                    Ok(Some(row)) => row,
                    Ok(None) => break,
                    Err(error) => {
                        migrate_result = Err(format!(
                            "Failed to read rows from source table {}: {error}",
                            plan.table
                        ));
                        break;
                    }
                };
                let params = match build_row_params(plan, &row) {
                    Ok(params) => params,
                    Err(error) => {
                        migrate_result = Err(format!(
                            "Failed converting row {} in table {}: {error}",
                            migrated_rows + 1,
                            plan.table
                        ));
                        break;
                    }
                };
                if let Err(error) = turso.execute(plan.insert_sql.clone(), params).await {
                    migrate_result = Err(format!(
                        "Failed inserting row {} into target table {}: {error}",
                        migrated_rows + 1,
                        plan.table
                    ));
                    break;
                }
                migrated_rows += 1;
            }
            if migrate_result.is_err() {
                break;
            }
            if migrated_rows != source_rows {
                migrate_result = Err(format!(
                    "Row count changed while migrating {}: source={source_rows} migrated={migrated_rows}",
                    plan.table
                ));
                break;
            }
            reports.push(TableReport {
                table: plan.table.clone(),
                source_rows: Some(source_rows),
                migrated_rows: Some(migrated_rows),
                target_rows: None,
                blob_source_bytes: None,
                blob_target_bytes: None,
                omitted_source_columns: plan.omitted_source_columns.clone(),
                synthesized_columns: plan.synthesized_columns.clone(),
                status: "migrated".to_string(),
                message: None,
            });
        }
        if let Err(error) = migrate_result {
            let _ = turso.execute("ROLLBACK", ()).await;
            let _ = tx.rollback().await;
            return Err(error);
        }
        turso
            .execute("COMMIT", ())
            .await
            .map_err(|error| format!("Failed to commit target transaction: {error}"))?;
        for (plan, report) in plans.iter().zip(reports.iter_mut()) {
            let target_rows = target_count(&turso, &plan.table).await?;
            let (blob_source_bytes, blob_target_bytes) =
                blob_totals(&mut *pg, &turso, plan).await?;
            report.target_rows = Some(target_rows);
            report.blob_source_bytes = blob_source_bytes;
            report.blob_target_bytes = blob_target_bytes;
            let mut status = if report.source_rows == Some(target_rows) {
                if report.status == "skipped" {
                    "skipped".to_string()
                } else {
                    "ok".to_string()
                }
            } else {
                "mismatch".to_string()
            };
            if let (Some(source_bytes), Some(target_bytes)) =
                (blob_source_bytes, blob_target_bytes)
            {
                if source_bytes != target_bytes {
                    status = "mismatch".to_string();
                    report.message = Some(format!(
                        "Blob byte total differs: source={source_bytes} target={target_bytes}"
                    ));
                }
            }
            if plan.table == "smart_search" || plan.table == "face_search" {
                let issues = target_embedding_issues(&turso, &plan.table).await?;
                if issues > 0 {
                    status = "mismatch".to_string();
                    report.message = Some(format!(
                        "{} embedding rows have invalid length (expected 2048 bytes f32)",
                        issues
                    ));
                }
            }
            report.status = status;
        }
    }

    let fk_violations = if args.dry_run {
        Vec::new()
    } else {
        foreign_key_violations(&turso).await?
    };

    let verification = if args.dry_run {
        json!({})
    } else {
        let summary = verification_summary(&turso, args.media_root.as_ref()).await?;
        let media_missing = summary.pointer("/media/missing").and_then(|value| value.as_i64()).unwrap_or(0);
        let gps_invalid = summary.pointer("/gps/invalid").and_then(|value| value.as_i64()).unwrap_or(0);
        let checksum_invalid = summary.pointer("/assetChecksums/invalidLength").and_then(|value| value.as_i64()).unwrap_or(0);
        if media_missing > 0 || gps_invalid > 0 || checksum_invalid > 0 {
            eprintln!("verification found media_missing={media_missing} gps_invalid={gps_invalid} checksum_invalid={checksum_invalid}");
        }
        summary
    };
    let mismatch = reports.iter().any(|report| report.status == "mismatch")
        || verification.pointer("/media/missing").and_then(|value| value.as_i64()).unwrap_or(0) > 0
        || verification.pointer("/gps/invalid").and_then(|value| value.as_i64()).unwrap_or(0) > 0
        || verification.pointer("/assetChecksums/invalidLength").and_then(|value| value.as_i64()).unwrap_or(0) > 0;
    if !args.dry_run && !args.verify_only {
        for kind in ["smart_search", "face_search"] {
            let _ = std::fs::remove_file(format!(
                "{}.{kind}.ann",
                args.sqlite_path.to_string_lossy()
            ));
        }
    }
    let report_json = json!({
        "mode": if args.dry_run { "dry-run" } else if args.verify_only { "verify-only" } else { "migrate" },
        "sqlite": args.sqlite_path.to_string_lossy(),
        "tables": reports.iter().map(|report| json!({
            "table": report.table,
            "status": report.status,
            "sourceRows": report.source_rows,
            "migratedRows": report.migrated_rows,
            "targetRows": report.target_rows,
            "blobSourceBytes": report.blob_source_bytes,
            "blobTargetBytes": report.blob_target_bytes,
            "omittedSourceColumns": report.omitted_source_columns,
            "synthesizedColumns": report.synthesized_columns,
            "message": report.message,
        })).collect::<Vec<_>>(),
        "skippedSourceTables": skipped_source_tables,
        "foreignKeyViolations": fk_violations,
        "verification": verification,
    });
    if let Some(path) = &args.report_path {
        std::fs::write(path, serde_json::to_string_pretty(&report_json).unwrap_or_default())
            .map_err(|error| format!("Failed to write report {}: {error}", path.display()))?;
    }
    if args.json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report_json).unwrap_or_default()
        );
    } else {
        println!(
            "Migration mode: {}",
            if args.dry_run {
                "dry-run"
            } else if args.verify_only {
                "verify-only"
            } else {
                "migrate"
            }
        );
        println!("Postgres source: {}", args.pg_url);
        println!("Turso/SQLite target: {}", args.sqlite_path.display());
        println!(
            "{:<24} {:<10} {:>10} {:>10} {:>10}  Notes",
            "Table", "Status", "Source", "Migrated", "Target"
        );
        for report in &reports {
            let mut notes = Vec::new();
            if !report.omitted_source_columns.is_empty() {
                notes.push(format!(
                    "omitted source cols: {}",
                    report.omitted_source_columns.join(",")
                ));
            }
            if !report.synthesized_columns.is_empty() {
                notes.push(format!(
                    "synthesized: {}",
                    report.synthesized_columns.join(",")
                ));
            }
            if let Some(message) = &report.message {
                notes.push(message.clone());
            }
            println!(
                "{:<24} {:<10} {:>10} {:>10} {:>10}  {}",
                report.table,
                report.status,
                report.source_rows.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
                report.migrated_rows.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
                report.target_rows.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
                notes.join("; ")
            );
        }
        let total_source: i64 = reports.iter().filter_map(|report| report.source_rows).sum();
        let total_target: i64 = reports.iter().filter_map(|report| report.target_rows).sum();
        println!(
            "Totals: source rows={}, target rows={}",
            total_source, total_target
        );
        println!(
            "Skipped source tables (feature not migrated / audit / transient): {}",
            if skipped_source_tables.is_empty() {
                "none".to_string()
            } else {
                skipped_source_tables.join(", ")
            }
        );
        if fk_violations.is_empty() {
            println!("Foreign key check: ok");
        } else {
            println!("Foreign key check: {} violation(s)", fk_violations.len());
            for violation in &fk_violations {
                println!("  {violation}");
            }
        }
        if !args.dry_run {
            println!("Verification: {verification}");
        }
    }

    let _ = tx.rollback().await;
    if mismatch || !fk_violations.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

#[tokio::main]
async fn main() {
    match run().await {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("immich-migrate-pg: {error}");
            std::process::exit(2);
        }
    }
}
