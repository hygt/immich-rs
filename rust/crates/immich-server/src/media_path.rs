use std::path::{Path, PathBuf};

use crate::state::AppState;

pub const LOGICAL_MEDIA_ROOT: &str = "/data";

pub fn logical_path(state: &AppState, physical: &Path) -> String {
    if let Ok(relative) = physical.strip_prefix(&state.config.media_location) {
        let relative = relative.to_string_lossy().replace('\\', "/");
        if relative.is_empty() || relative == "." {
            return LOGICAL_MEDIA_ROOT.to_string();
        }
        return format!("{LOGICAL_MEDIA_ROOT}/{relative}");
    }
    physical.to_string_lossy().to_string()
}

pub fn resolve_path(state: &AppState, stored: &str) -> PathBuf {
    if stored == LOGICAL_MEDIA_ROOT {
        return state.config.media_location.clone();
    }
    if let Some(rest) = stored.strip_prefix("/data/") {
        return state.config.media_location.join(rest);
    }
    if let Some(rest) = stored.strip_prefix("/test-assets/") {
        if let Some(root) = &state.config.test_asset_dir {
            return root.join(rest);
        }
    }
    PathBuf::from(stored)
}
