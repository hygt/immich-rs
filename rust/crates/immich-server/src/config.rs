use std::env;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub database_path: PathBuf,
    pub media_location: PathBuf,
    pub test_asset_dir: Option<PathBuf>,
    pub web_root: Option<PathBuf>,
    pub env: String,
    pub build: String,
    pub build_url: String,
    pub build_image: String,
    pub build_image_url: String,
    pub source_ref: String,
    pub source_commit: String,
    pub source_url: String,
    pub repository: String,
    pub repository_url: String,
    pub machine_learning_enabled: bool,
    pub reverse_geocoding_enabled: bool,
    pub map_enabled: bool,
    pub trash_enabled: bool,
    pub password_login_enabled: bool,
    pub public_users: bool,
    pub login_page_message: String,
    pub oauth_button_text: String,
    pub external_domain: String,
    pub trash_days: i64,
    pub user_delete_delay: i64,
    pub min_faces: i64,
    pub testing: bool,
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_bool(key: &str, default: bool) -> bool {
    match env::var(key) {
        Ok(value) => matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

impl AppConfig {
    pub fn from_env() -> Self {
        let database_path = env::var("IMMICH_DATABASE_PATH")
            .or_else(|_| env::var("DB_DATABASE_PATH"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./immich.db"));
        let media_location = env::var("IMMICH_MEDIA_LOCATION")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./data"));
        let test_asset_dir = env::var("IMMICH_TEST_ASSET_DIR").ok().map(PathBuf::from);
        let web_root = env::var("IMMICH_WEB_ROOT").ok().map(PathBuf::from);
        let env_name = env_or("IMMICH_ENV", "production");
        let build = env_or("IMMICH_BUILD", "0000000000");
        let source_commit = env_or(
            "IMMICH_SOURCE_COMMIT",
            "0000000000000000000000000000000000000000",
        );
        Self {
            host: env_or("IMMICH_HOST", "0.0.0.0"),
            port: env::var("IMMICH_PORT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(2283),
            database_path,
            media_location,
            test_asset_dir,
            web_root,
            testing: env_name == "testing",
            env: env_name,
            build_url: env::var("IMMICH_BUILD_URL").unwrap_or_else(|_| {
                format!("https://github.com/immich-app/immich/actions/runs/{build}")
            }),
            build,
            build_image: env_or("IMMICH_BUILD_IMAGE", "immich-server"),
            build_image_url: env_or(
                "IMMICH_BUILD_IMAGE_URL",
                "https://github.com/immich-app/immich/pkgs/container/immich-server",
            ),
            source_ref: env_or("IMMICH_SOURCE_REF", ""),
            source_url: env::var("IMMICH_SOURCE_URL").unwrap_or_else(|_| {
                format!("https://github.com/immich-app/immich/commit/{source_commit}")
            }),
            source_commit,
            repository: env_or("IMMICH_REPOSITORY", "immich-app/immich"),
            repository_url: env_or(
                "IMMICH_REPOSITORY_URL",
                "https://github.com/immich-app/immich",
            ),
            machine_learning_enabled: env_bool("IMMICH_CONFIG_MACHINE_LEARNING_ENABLED", true),
            reverse_geocoding_enabled: env_bool("IMMICH_CONFIG_REVERSE_GEOCODING_ENABLED", true),
            map_enabled: env_bool("IMMICH_CONFIG_MAP_ENABLED", true),
            trash_enabled: env_bool("IMMICH_CONFIG_TRASH_ENABLED", true),
            password_login_enabled: env_bool("IMMICH_CONFIG_PASSWORD_LOGIN_ENABLED", true),
            public_users: env_bool("IMMICH_CONFIG_SERVER_PUBLIC_USERS", true),
            login_page_message: env_or("IMMICH_CONFIG_SERVER_LOGIN_PAGE_MESSAGE", ""),
            oauth_button_text: env_or("IMMICH_CONFIG_OAUTH_BUTTON_TEXT", "Login with OAuth"),
            external_domain: env_or("IMMICH_CONFIG_SERVER_EXTERNAL_DOMAIN", ""),
            trash_days: 30,
            user_delete_delay: 7,
            min_faces: 3,
        }
    }
}
