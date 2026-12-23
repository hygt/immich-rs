use serde_json::{Value, json};

pub fn default_preferences() -> Value {
    json!({
        "albums": { "defaultAssetOrder": "desc" },
        "folders": { "enabled": false, "sidebarWeb": false },
        "memories": { "enabled": true, "duration": 5, "sidebarWeb": false },
        "people": {
            "enabled": true,
            "sidebarWeb": false,
            "minimumFaces": 3,
            "updateStrategy": "everyone"
        },
        "sharedLinks": { "enabled": true, "sidebarWeb": false },
        "ratings": { "enabled": false },
        "tags": { "enabled": false, "sidebarWeb": false },
        "emailNotifications": { "enabled": true, "albumInvite": true, "albumUpdate": true },
        "appriseNotifications": {
            "enabled": false,
            "albumInvite": true,
            "albumUpdate": true,
            "urls": [],
            "useServerConfig": false,
            "tag": ""
        },
        "download": { "archiveSize": 4294967296i64, "includeEmbeddedVideos": false },
        "purchase": {
            "showSupportBadge": true,
            "hideBuyButtonUntil": "2022-02-12T00:00:00.000Z"
        },
        "cast": { "gCastEnabled": false },
        "recentlyAdded": { "sidebarWeb": false }
    })
}

pub fn merge_values(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                if let Some(existing) = base_map.get_mut(key) {
                    merge_values(existing, value);
                } else {
                    base_map.insert(key.clone(), value.clone());
                }
            }
        }
        (base_value, patch_value) => {
            *base_value = patch_value.clone();
        }
    }
}

pub fn preferences_with_patch(patch: Option<Value>) -> Value {
    let mut prefs = default_preferences();
    if let Some(patch) = patch {
        merge_values(&mut prefs, &patch);
    }
    prefs
}
