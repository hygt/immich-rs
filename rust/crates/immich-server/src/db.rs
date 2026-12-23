use std::path::Path;
use std::sync::{Arc, RwLock};

use crate::error::ApiResult;
use turso::{Builder, Connection, Database, Row, Value};

pub const SCHEMA: &str = include_str!("../schema.sql");

#[derive(Clone)]
pub struct Db {
    database: Arc<RwLock<Option<Database>>>,
}

async fn open_database(path: &str) -> ApiResult<Database> {
    Builder::new_local(path)
        .experimental_multiprocess_wal(true)
        .build()
        .await
        .map_err(|error| {
            crate::error::ApiError::Internal(format!("Unable to open database: {error}"))
        })
}

impl Db {
    pub async fn open(path: &str) -> ApiResult<Self> {
        let database = open_database(path).await?;
        let db = Self {
            database: Arc::new(RwLock::new(Some(database))),
        };
        let conn = db.connect().await?;
        conn.execute_batch(SCHEMA).await?;
        Ok(db)
    }

    pub async fn connect(&self) -> ApiResult<Connection> {
        let database = self
            .database
            .read()
            .map_err(|_| crate::error::ApiError::Internal("Database lock poisoned".to_string()))?
            .clone()
            .ok_or_else(|| crate::error::ApiError::Internal("Database is unavailable".to_string()))?;
        let conn = database.connect()?;
        conn.execute_batch("PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON;")
            .await?;
        Ok(conn)
    }

    pub async fn reopen_from(&self, path: &Path) -> ApiResult<()> {
        {
            let mut current = self
                .database
                .write()
                .map_err(|_| crate::error::ApiError::Internal("Database lock poisoned".to_string()))?;
            *current = None;
        }
        tokio::task::yield_now().await;
        let database = open_database(&path.to_string_lossy()).await?;
        let conn = database.connect()?;
        conn.execute_batch("PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON;")
            .await?;
        conn.execute_batch(SCHEMA).await?;
        drop(conn);
        let mut current = self
            .database
            .write()
            .map_err(|_| crate::error::ApiError::Internal("Database lock poisoned".to_string()))?;
        *current = Some(database);
        Ok(())
    }
}

pub fn text(row: &Row, idx: usize) -> ApiResult<String> {
    match row.get_value(idx)? {
        Value::Text(value) => Ok(value),
        Value::Null => Ok(String::new()),
        value => Err(crate::error::ApiError::Internal(format!(
            "Expected text in column {idx}, found {value:?}"
        ))),
    }
}

pub fn opt_text(row: &Row, idx: usize) -> ApiResult<Option<String>> {
    match row.get_value(idx)? {
        Value::Text(value) => Ok(Some(value)),
        Value::Null => Ok(None),
        value => Err(crate::error::ApiError::Internal(format!(
            "Expected text in column {idx}, found {value:?}"
        ))),
    }
}

pub fn integer(row: &Row, idx: usize) -> ApiResult<i64> {
    match row.get_value(idx)? {
        Value::Integer(value) => Ok(value),
        Value::Real(value) => Ok(value as i64),
        Value::Null => Ok(0),
        value => Err(crate::error::ApiError::Internal(format!(
            "Expected integer in column {idx}, found {value:?}"
        ))),
    }
}

pub fn opt_integer(row: &Row, idx: usize) -> ApiResult<Option<i64>> {
    match row.get_value(idx)? {
        Value::Integer(value) => Ok(Some(value)),
        Value::Real(value) => Ok(Some(value as i64)),
        Value::Null => Ok(None),
        value => Err(crate::error::ApiError::Internal(format!(
            "Expected integer in column {idx}, found {value:?}"
        ))),
    }
}

pub fn opt_real(row: &Row, idx: usize) -> ApiResult<Option<f64>> {
    match row.get_value(idx)? {
        Value::Real(value) => Ok(Some(value)),
        Value::Integer(value) => Ok(Some(value as f64)),
        Value::Null => Ok(None),
        value => Err(crate::error::ApiError::Internal(format!(
            "Expected real in column {idx}, found {value:?}"
        ))),
    }
}

pub fn bool_int(row: &Row, idx: usize) -> ApiResult<bool> {
    Ok(integer(row, idx)? != 0)
}

pub fn blob(row: &Row, idx: usize) -> ApiResult<Vec<u8>> {
    match row.get_value(idx)? {
        Value::Blob(value) => Ok(value),
        value => Err(crate::error::ApiError::Internal(format!(
            "Expected blob in column {idx}, found {value:?}"
        ))),
    }
}
