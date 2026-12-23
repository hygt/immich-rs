use crate::config::AppConfig;
use crate::db::Db;
use crate::realtime::Realtime;
use immich_ml::MlEngine;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub config: AppConfig,
    pub realtime: Realtime,
    pub ml: Arc<MlEngine>,
}
