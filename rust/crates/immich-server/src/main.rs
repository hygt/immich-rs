use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post, put};

use tower_http::trace::TraceLayer;

use immich_server::config::AppConfig;
use immich_server::db::Db;
use immich_server::realtime::Realtime;
use immich_server::state::AppState;

use immich_server::*;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "immich_server=info,tower_http=warn".into()),
        )
        .init();

    let config = AppConfig::from_env();
    if let Some(parent) = config.database_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let db = Db::open(&config.database_path.to_string_lossy())
        .await
        .expect("failed to open database");
    let addr = format!("{}:{}", config.host, config.port);
    let state = AppState {
        db,
        config,
        realtime: Realtime::new(),
        ml: immich_ml::MlEngine::from_env(),
    };

    immich_server::text_index::ensure_indexed(&state)
        .await
        .expect("failed to initialize text search index");
    immich_server::jobs::spawn_worker(state.clone());
    tokio::spawn(immich_server::vector_index::flush_loop(state.clone()));
    tokio::spawn(immich_server::vector_index::maintain_loop(state.clone()));
    {
        let ml = state.ml.clone();
        let _ = tokio::task::spawn_blocking(move || immich_ml::http::preload_from_env(&ml));
    }

    let app = Router::new()
        .route("/metrics", get(observability::metrics))
        .route("/healthz", get(observability::healthz))
        .route("/readyz", get(observability::readyz))
        .route("/share/{key}", get(routes_shared_links::share_page_key))
        .route("/s/{slug}", get(routes_shared_links::share_page_slug))
        .route("/.well-known/immich", get(routes_extra::well_known))
        .route("/custom.css", get(routes_extra::custom_css))
        .route("/api/server/ping", get(routes_server::ping))
        .route("/api/server/version", get(routes_server::version))
        .route(
            "/api/server/version-history",
            get(routes_server::version_history),
        )
        .route("/api/server/features", get(routes_server::features))
        .route("/api/server/config", get(routes_server::server_config))
        .route("/api/server/about", get(routes_server::about))
        .route("/api/server/storage", get(routes_server::storage))
        .route("/api/server/statistics", get(routes_server::statistics))
        .route("/api/server/media-types", get(routes_server::media_types))
        .route("/api/server/license", get(routes_server::get_license))
        .route(
            "/api/server/license",
            put(routes_server::set_license).delete(routes_server::delete_license),
        )
        .route("/api/server/apk-links", get(routes_server::apk_links))
        .route(
            "/api/server/version-check",
            get(routes_server::version_check),
        )
        .route(
            "/api/admin/database-backups",
            get(routes_admin::list_database_backups)
                .delete(routes_admin::delete_database_backup),
        )
        .route(
            "/api/admin/database-backups/start-restore",
            post(routes_admin::start_database_restore),
        )
        .route(
            "/api/admin/database-backups/upload",
            post(routes_admin::upload_database_backup),
        )
        .route(
            "/api/admin/database-backups/{filename}",
            get(routes_admin::download_database_backup),
        )
        .route(
            "/api/admin/maintenance",
            post(routes_admin::set_maintenance_mode),
        )
        .route(
            "/api/admin/maintenance/login",
            post(routes_admin::maintenance_login),
        )
        .route(
            "/api/admin/maintenance/status",
            get(routes_admin::maintenance_status),
        )
        .route(
            "/api/admin/maintenance/detect-install",
            get(routes_admin::detect_install),
        )
        .route(
            "/api/activities",
            get(routes_stubs::empty_array).post(routes_stubs::create_activity),
        )
        .route(
            "/api/activities/statistics",
            get(routes_stubs::activity_statistics),
        )
        .route(
            "/api/activities/{id}",
            axum::routing::delete(routes_stubs::no_content),
        )
        .route(
            "/api/memories",
            get(routes_stubs::empty_array).post(routes_stubs::created_empty),
        )
        .route("/api/memories/statistics", get(routes_stubs::memory_statistics))
        .route(
            "/api/memories/{id}",
            get(routes_stubs::not_found)
                .patch(routes_stubs::no_content)
                .put(routes_stubs::no_content)
                .delete(routes_stubs::no_content),
        )
        .route(
            "/api/memories/{id}/assets",
            put(routes_stubs::empty_array).delete(routes_stubs::empty_array),
        )
        .route(
            "/api/notifications",
            get(routes_stubs::empty_array)
                .put(routes_stubs::no_content)
                .delete(routes_stubs::no_content),
        )
        .route(
            "/api/notifications/apprise/tags",
            get(routes_stubs::apprise_tags),
        )
        .route(
            "/api/notifications/{id}",
            get(routes_stubs::not_found)
                .put(routes_stubs::not_found)
                .delete(routes_stubs::no_content),
        )
        .route(
            "/api/admin/notifications",
            post(routes_stubs::admin_no_content),
        )
        .route(
            "/api/admin/notifications/templates/{name}",
            post(routes_stubs::admin_no_content),
        )
        .route(
            "/api/admin/notifications/templates/{name}/preview",
            post(routes_stubs::admin_no_content),
        )
        .route(
            "/api/admin/notifications/test-apprise",
            post(routes_stubs::admin_no_content),
        )
        .route(
            "/api/admin/notifications/test-email",
            post(routes_stubs::admin_no_content),
        )
        .route(
            "/api/oauth/authorize",
            post(routes_stubs::oauth_not_enabled),
        )
        .route(
            "/api/oauth/callback",
            post(routes_stubs::oauth_not_enabled),
        )
        .route(
            "/api/oauth/link",
            post(routes_stubs::oauth_link_not_enabled),
        )
        .route(
            "/api/oauth/unlink",
            post(routes_stubs::oauth_link_not_enabled),
        )
        .route(
            "/api/oauth/backchannel-logout",
            post(routes_stubs::ok_empty),
        )
        .route(
            "/api/oauth/mobile-redirect",
            get(routes_stubs::oauth_mobile_redirect),
        )
        .route(
            "/api/passkeys",
            get(routes_stubs::empty_array),
        )
        .route(
            "/api/passkeys/{id}",
            get(routes_stubs::not_found)
                .patch(routes_stubs::not_found)
                .delete(routes_stubs::no_content),
        )
        .route(
            "/api/passkeys/registration/start",
            post(routes_stubs::passkey_not_enabled),
        )
        .route(
            "/api/passkeys/registration/finish",
            post(routes_stubs::passkey_not_enabled),
        )
        .route(
            "/api/passkeys/authentication/start",
            post(routes_stubs::passkey_authentication_not_enabled),
        )
        .route(
            "/api/passkeys/authentication/finish",
            post(routes_stubs::passkey_authentication_not_enabled),
        )
        .route(
            "/api/plugins",
            get(routes_stubs::empty_array),
        )
        .route(
            "/api/plugins/methods",
            get(routes_stubs::empty_array),
        )
        .route(
            "/api/plugins/templates",
            get(routes_stubs::empty_array),
        )
        .route(
            "/api/plugins/{id}",
            get(routes_stubs::not_found),
        )
        .route(
            "/api/workflows",
            get(routes_stubs::empty_array).post(routes_stubs::created_empty),
        )
        .route(
            "/api/workflows/triggers",
            get(routes_stubs::workflow_triggers),
        )
        .route(
            "/api/workflows/{id}",
            get(routes_stubs::not_found)
                .patch(routes_stubs::not_found)
                .put(routes_stubs::not_found)
                .delete(routes_stubs::no_content),
        )
        .route(
            "/api/workflows/{id}/logs",
            get(routes_stubs::empty_array),
        )
        .route(
            "/api/workflows/{id}/share",
            get(routes_stubs::not_found),
        )
        .route(
            "/api/people/users",
            get(routes_stubs::empty_array)
                .put(routes_stubs::empty_array)
                .delete(routes_stubs::no_content),
        )
        .route(
            "/api/cluster-groups/requests",
            get(routes_stubs::empty_array),
        )
        .route(
            "/api/cluster-groups/requests/{id}",
            axum::routing::delete(routes_stubs::no_content),
        )
        .route(
            "/api/cluster-groups/requests/{id}/accept",
            post(routes_stubs::no_content),
        )
        .route(
            "/api/cluster-groups/{id}/requests",
            get(routes_stubs::empty_array).put(routes_stubs::created_empty),
        )
        .route(
            "/api/cluster-groups/{id}/users",
            get(routes_stubs::empty_array),
        )
        .route(
            "/api/cluster-groups/{id}/leave",
            post(routes_stubs::no_content),
        )
        .route(
            "/api/cluster-groups/{id}/regenerate-people",
            post(routes_stubs::no_content),
        )
        .route(
            "/api/admin/config/fields",
            get(routes_stubs::admin_config_fields),
        )
        .route(
            "/api/admin/config/storage-template",
            get(routes_stubs::admin_storage_template),
        )
        .route(
            "/api/admin/config/storage-template/preview",
            post(routes_stubs::admin_storage_template_preview),
        )
        .route(
            "/api/view/folder",
            get(routes_stubs::view_folder),
        )
        .route(
            "/api/view/folder/unique-paths",
            get(routes_stubs::view_unique_paths),
        )
        .route(
            "/api/asset-files",
            get(routes_stubs::search_asset_files),
        )
        .route(
            "/api/asset-files/{id}",
            get(routes_stubs::get_asset_file).delete(routes_stubs::delete_asset_file),
        )
        .route(
            "/api/asset-files/{id}/download",
            get(routes_stubs::download_asset_file),
        )
        .route(
            "/api/assets/metadata",
            put(routes_stubs::upsert_assets_metadata)
                .delete(routes_stubs::delete_assets_metadata),
        )
        .route(
            "/api/assets/copy",
            put(routes_stubs::copy_asset),
        )
        .route(
            "/api/duplicates",
            get(routes_stubs::list_duplicates).delete(routes_stubs::delete_duplicates),
        )
        .route(
            "/api/duplicates/resolve",
            post(routes_stubs::resolve_duplicates),
        )
        .route(
            "/api/duplicates/{id}",
            axum::routing::delete(routes_stubs::delete_duplicate),
        )
        .route(
            "/api/assets/{id}/video/stream/main.m3u8",
            get(routes_stubs::video_stream_not_found),
        )
        .route(
            "/api/assets/{id}/video/stream/{sessionId}",
            axum::routing::delete(routes_stubs::no_content),
        )
        .route(
            "/api/assets/{id}/video/stream/{sessionId}/{variantIndex}/playlist.m3u8",
            get(routes_stubs::video_stream_not_found),
        )
        .route(
            "/api/assets/{id}/video/stream/{sessionId}/{variantIndex}/{filename}",
            get(routes_stubs::video_stream_not_found),
        )
        .route(
            "/api/auth/pin-code",
            post(routes_stubs::pin_code_stub)
                .put(routes_stubs::pin_code_stub)
                .delete(routes_stubs::no_content),
        )
        .route(
            "/api/users/me/calendar-heatmap",
            get(routes_stubs::calendar_heatmap),
        )
        .route(
            "/api/users/profile-image",
            post(routes_stubs::create_profile_image)
                .delete(routes_stubs::delete_profile_image),
        )
        .route(
            "/api/users/{id}/profile-image",
            get(routes_stubs::get_profile_image),
        )
        .route(
            "/api/admin/users/{id}/calendar-heatmap",
            get(routes_stubs::admin_calendar_heatmap),
        )
        .route(
            "/api/admin/users/{id}/sessions",
            get(routes_stubs::admin_user_sessions),
        )
        .route(
            "/api/admin/users/{id}/statistics",
            get(routes_stubs::admin_user_statistics),
        )
        .route(
            "/api/sync/stream",
            post(routes_sync::sync_stream),
        )
        .route(
            "/api/sync/ack",
            get(routes_sync::get_sync_ack)
                .post(routes_sync::set_sync_ack)
                .delete(routes_sync::delete_sync_ack),
        )
        .route(
            "/api/admin/integrity/summary",
            get(routes_integrity::get_integrity_summary),
        )
        .route(
            "/api/admin/integrity/report",
            get(routes_integrity::get_integrity_report),
        )
        .route(
            "/api/admin/integrity/report/{type}/csv",
            get(routes_integrity::get_integrity_report_csv),
        )
        .route(
            "/api/admin/integrity/report/{id}",
            axum::routing::delete(routes_integrity::delete_integrity_report),
        )
        .route(
            "/api/admin/integrity/report/{id}/file",
            get(routes_integrity::get_integrity_report_file),
        )
        .route(
            "/api/auth/admin-sign-up",
            post(routes_server::admin_sign_up),
        )
        .route("/api/auth/login", post(routes_auth::login))
        .route("/api/auth/logout", post(routes_auth::logout))
        .route("/api/auth/validateToken", post(routes_auth::validate_token))
        .route("/api/auth/status", get(routes_auth::auth_status))
        .route(
            "/api/auth/change-password",
            post(routes_auth::change_password),
        )
        .route("/api/auth/code", post(routes_auth::create_code))
        .route("/api/auth/exchange", post(routes_auth::exchange_code))
        .route("/api/auth/session/lock", post(routes_auth::status_stub))
        .route("/api/auth/session/unlock", post(routes_auth::status_stub))
        .route(
            "/api/admin/auth/unlink-all",
            post(routes_auth::admin_unlink_all),
        )
        .route(
            "/api/system-metadata/admin-onboarding",
            get(routes_auth::get_admin_onboarding).post(routes_auth::update_onboarding),
        )
        .route(
            "/api/system-metadata/reverse-geocoding-state",
            get(routes_auth::reverse_geocoding_state),
        )
        .route(
            "/api/system-metadata/version-check-state",
            get(routes_auth::version_check_state),
        )
        .route(
            "/api/admin/users",
            get(routes_auth::list_users_admin).post(routes_auth::create_user_admin),
        )
        .route(
            "/api/admin/users/{id}",
            get(routes_auth::get_user_admin)
                .patch(routes_auth::update_user_admin)
                .put(routes_auth::update_user_admin)
                .delete(routes_auth::delete_user_admin),
        )
        .route(
            "/api/admin/users/{id}/restore",
            post(routes_auth::restore_user_admin),
        )
        .route(
            "/api/admin/users/{id}/preferences",
            get(routes_users::get_admin_user_preferences)
                .patch(routes_users::update_admin_user_preferences)
                .put(routes_users::update_admin_user_preferences),
        )
        .route("/api/socket.io", get(realtime::socket_io))
        .route("/api/socket.io/", get(realtime::socket_io))
        .route(
            "/api/uploads",
            post(routes_uploads::start_upload).options(routes_uploads::get_upload_options),
        )
        .route(
            "/api/uploads/{id}",
            get(routes_uploads::get_upload_status)
                .head(routes_uploads::get_upload_status)
                .patch(routes_uploads::resume_upload)
                .delete(routes_uploads::cancel_upload),
        )
        .route(
            "/api/uploads/{id}/sidecar",
            put(routes_uploads::upload_sidecar),
        )
        .route("/api/search/metadata", post(routes_search::search_metadata))
        .route("/api/search/smart", post(routes_search::search_smart))
        .route("/api/search/statistics", post(routes_search::search_statistics))
        .route("/api/search/large-assets", post(routes_search::search_large_assets))
        .route("/api/search/person", get(routes_search::search_person))
        .route("/api/search/random", post(routes_search::search_random))
        .route("/api/search/explore", get(routes_search::search_explore))
        .route("/api/search/places", get(routes_search::search_places))
        .route("/api/search/cities", get(routes_search::search_cities))
        .route(
            "/api/search/suggestions",
            get(routes_search::search_suggestions),
        )
        .route(
            "/api/timeline/buckets",
            get(routes_timeline::get_time_buckets),
        )
        .route(
            "/api/timeline/bucket",
            get(routes_timeline::get_time_bucket),
        )
        .route("/api/map/markers", get(routes_map::map_markers))
        .route("/api/map/reverse-geocode", get(routes_map::reverse_geocode))
        .route("/api/download/info", post(routes_download::download_info))
        .route(
            "/api/download/archive",
            post(routes_download::download_archive),
        )
        .route("/api/trash/empty", post(routes_trash::empty_trash))
        .route("/api/trash/restore", post(routes_trash::restore_trash))
        .route(
            "/api/trash/restore/assets",
            post(routes_trash::restore_assets),
        )
        .route("/api/assets/statistics", get(routes_assets::statistics))
        .route("/api/assets", post(routes_assets::upload_asset))
        .route(
            "/api/assets",
            put(routes_assets::update_assets_bulk).patch(routes_assets::update_assets_bulk),
        )
        .route(
            "/api/assets/",
            put(routes_assets::update_assets_bulk).patch(routes_assets::update_assets_bulk),
        )
        .route(
            "/api/assets",
            axum::routing::delete(routes_assets::delete_assets),
        )
        .route(
            "/api/assets/bulk-upload-check",
            post(routes_assets::bulk_upload_check),
        )
        .route(
            "/api/assets/{id}",
            get(routes_assets::get_asset)
                .put(routes_assets::update_asset)
                .patch(routes_assets::update_asset),
        )
        .route("/api/assets/{id}/original", get(routes_assets::original))
        .route("/api/assets/{id}/thumbnail", get(routes_assets::thumbnail))
        .route(
            "/api/assets/{id}/video/playback",
            get(routes_assets::playback),
        )
        .route(
            "/api/assets/{id}/metadata",
            get(routes_assets::get_metadata).put(routes_assets::upsert_metadata),
        )
        .route(
            "/api/assets/{id}/metadata/{key}",
            get(routes_assets::get_metadata_by_key).delete(routes_assets::delete_metadata_by_key),
        )
        .route("/api/assets/{id}/ocr", get(routes_assets::ocr_empty))
        .route(
            "/api/assets/{id}/edits",
            get(routes_assets::get_asset_edits)
                .put(routes_assets::asset_edits_put)
                .delete(routes_assets::asset_edits_delete),
        )
        .route("/api/assets/jobs", post(routes_assets::run_asset_jobs))
        .route(
            "/api/partners",
            get(routes_social::list_partners).post(routes_social::create_partner),
        )
        .route(
            "/api/partners/{id}",
            put(routes_social::update_partner).delete(routes_social::remove_partner),
        )
        .route(
            "/api/people",
            get(routes_social::list_people)
                .post(routes_social::create_person)
                .put(routes_social::update_people)
                .delete(routes_social::delete_people),
        )
        .route(
            "/api/people/{id}",
            get(routes_social::get_person)
                .patch(routes_social::update_person)
                .put(routes_social::update_person)
                .delete(routes_social::delete_person),
        )
        .route(
            "/api/people/{id}/statistics",
            get(routes_social::person_statistics),
        )
        .route("/api/faces", get(routes_faces::get_faces).post(routes_faces::create_face))
        .route(
            "/api/faces/{id}",
            put(routes_faces::reassign_face).delete(routes_faces::delete_face),
        )
        .route(
            "/api/people/{id}/thumbnail",
            get(routes_social::person_thumbnail),
        )
        .route(
            "/api/people/{id}/reassign",
            put(routes_social::reassign_faces),
        )
        .route("/api/people/{id}/merge", post(routes_social::merge_person))
        .route("/api/people/merge", post(routes_social::merge_people))
        .route(
            "/api/albums",
            get(routes_albums::list_albums).post(routes_albums::create_album),
        )
        .route("/api/albums/statistics", get(routes_albums::statistics))
        .route(
            "/api/albums/assets",
            put(routes_albums::add_assets_to_albums),
        )
        .route(
            "/api/albums/{id}",
            get(routes_albums::get_album)
                .patch(routes_albums::update_album)
                .delete(routes_albums::delete_album),
        )
        .route(
            "/api/albums/{id}/assets",
            put(routes_albums::add_assets).delete(routes_albums::remove_assets),
        )
        .route("/api/albums/{id}/users", put(routes_albums::add_users))
        .route(
            "/api/albums/{id}/user/{userId}",
            put(routes_albums::update_user).delete(routes_albums::remove_user),
        )
        .route(
            "/api/albums/{id}/contributions",
            get(routes_albums::contributions),
        )
        .route(
            "/api/albums/{id}/map-markers",
            get(routes_albums::map_markers),
        )
        .route(
            "/api/tags",
            get(routes_tags::list_tags)
                .post(routes_tags::create_tag)
                .put(routes_tags::upsert_tags),
        )
        .route(
            "/api/tags/assets",
            put(routes_tags::bulk_tag_assets).delete(routes_tags::bulk_untag_assets),
        )
        .route(
            "/api/tags/assets/search",
            post(routes_tags::tags_for_assets),
        )
        .route(
            "/api/tags/{id}",
            get(routes_tags::get_tag)
                .patch(routes_tags::update_tag)
                .put(routes_tags::update_tag)
                .delete(routes_tags::delete_tag),
        )
        .route(
            "/api/tags/{id}/assets",
            put(routes_tags::tag_assets).delete(routes_tags::untag_assets),
        )
        .route(
            "/api/stacks",
            get(routes_stacks::list_stacks)
                .post(routes_stacks::create_stack)
                .delete(routes_stacks::delete_stacks),
        )
        .route(
            "/api/stacks/{id}",
            get(routes_stacks::get_stack)
                .patch(routes_stacks::update_stack)
                .put(routes_stacks::update_stack)
                .delete(routes_stacks::delete_stack),
        )
        .route(
            "/api/stacks/{id}/assets/{assetId}",
            axum::routing::delete(routes_stacks::remove_asset_from_stack),
        )
        .route(
            "/api/shared-links",
            get(routes_shared_links::list_shared_links)
                .post(routes_shared_links::create_shared_link),
        )
        .route(
            "/api/shared-links/me",
            get(routes_shared_links::get_my_shared_link),
        )
        .route(
            "/api/shared-links/login",
            post(routes_shared_links::login_shared_link),
        )
        .route(
            "/api/shared-links/{id}",
            get(routes_shared_links::get_shared_link)
                .patch(routes_shared_links::update_shared_link)
                .delete(routes_shared_links::delete_shared_link),
        )
        .route(
            "/api/shared-links/{id}/assets",
            put(routes_shared_links::add_link_assets)
                .delete(routes_shared_links::remove_link_assets),
        )
        .route(
            "/api/sessions",
            get(routes_sessions::list_sessions)
                .post(routes_sessions::create_session_endpoint)
                .delete(routes_sessions::delete_all_sessions),
        )
        .route(
            "/api/sessions/{id}",
            get(routes_sessions::get_session)
                .patch(routes_sessions::update_session)
                .put(routes_sessions::update_session)
                .delete(routes_sessions::delete_session),
        )
        .route(
            "/api/sessions/{id}/lock",
            post(routes_sessions::lock_session),
        )
        .route(
            "/api/system-config",
            get(routes_config::get_system_config).put(routes_config::update_system_config),
        )
        .route(
            "/api/system-config/defaults",
            get(routes_config::get_system_config_defaults),
        )
        .route(
            "/api/system-config/storage-template-options",
            get(routes_config::storage_template_options),
        )
        .route(
            "/api/admin/config",
            get(routes_config::get_system_config)
                .put(routes_config::update_system_config)
                .patch(routes_config::update_system_config),
        )
        .route(
            "/api/admin/config/defaults",
            get(routes_config::get_system_config_defaults),
        )
        .route("/api/config", get(routes_config::get_user_config))
        .route(
            "/api/config/defaults",
            get(routes_config::get_user_config_defaults),
        )
        .route("/api/public/config", get(routes_config::get_public_config))
        .route(
            "/api/public/config/defaults",
            get(routes_config::get_public_config_defaults),
        )
        .route(
            "/api/libraries",
            get(routes_libraries::list_libraries).post(routes_libraries::create_library),
        )
        .route(
            "/api/libraries/{id}",
            get(routes_libraries::get_library)
                .patch(routes_libraries::update_library)
                .put(routes_libraries::update_library)
                .delete(routes_libraries::delete_library),
        )
        .route("/api/libraries/{id}/scan", post(routes_libraries::for_scan))
        .route(
            "/api/libraries/{id}/validate",
            post(routes_libraries::scan_library),
        )
        .route(
            "/api/libraries/{id}/statistics",
            get(routes_libraries::library_statistics),
        )
        .route("/api/users", get(routes_users::list_users))
        .route(
            "/api/users/me",
            get(routes_users::get_me)
                .patch(routes_users::update_me)
                .put(routes_users::update_me),
        )
        .route(
            "/api/users/me/preferences",
            get(routes_users::get_my_preferences)
                .patch(routes_users::update_my_preferences)
                .put(routes_users::update_my_preferences),
        )
        .route(
            "/api/users/me/onboarding",
            get(routes_users::get_my_onboarding)
                .put(routes_users::set_my_onboarding)
                .delete(routes_users::delete_my_onboarding),
        )
        .route(
            "/api/users/me/license",
            get(routes_users::get_my_license)
                .put(routes_users::set_my_license)
                .delete(routes_users::delete_my_license),
        )
        .route("/api/users/{id}", get(routes_users::get_user))
        .route(
            "/api/api-keys",
            get(routes_extra::list_api_keys).post(routes_extra::create_api_key),
        )
        .route("/api/api-keys/me", get(routes_extra::get_my_api_key))
        .route(
            "/api/api-keys/{id}",
            get(routes_extra::get_api_key)
                .patch(routes_extra::update_api_key)
                .put(routes_extra::update_api_key)
                .delete(routes_extra::delete_api_key),
        )
        .route(
            "/api/api-keys/{id}/rotate",
            post(routes_extra::rotate_api_key),
        )
        .route(
            "/api/jobs",
            get(routes_jobs::queues_legacy).post(routes_jobs::create_job),
        )
        .route("/api/jobs/{name}", put(routes_jobs::queue_command))
        .route("/api/queues", get(routes_jobs::queues_list))
        .route(
            "/api/queues/{name}",
            get(routes_jobs::get_queue)
                .put(routes_jobs::queue_command)
                .post(routes_jobs::queue_command),
        )
        .route(
            "/api/queues/{name}/jobs",
            get(routes_jobs::queue_jobs_list).delete(routes_jobs::queue_jobs_delete),
        )
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .fallback(routes_static::spa_fallback)
        .layer(axum::middleware::from_fn(cors_middleware))
        .layer(axum::middleware::from_fn(observability::middleware))
        .layer(TraceLayer::new_for_http());
    let testing = state.config.testing;
    let listen_host = state.config.host.clone();
    let listen_port = state.config.port;
    let app = if testing {
        app.merge(routes_test::test_router())
    } else {
        app
    };
    let app = app.with_state(state);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("failed to bind");
    tracing::info!("Immich Rust server listening on {addr}");
    if listen_host == "0.0.0.0" {
        if let Ok(ipv6) = tokio::net::TcpListener::bind(format!("[::]:{listen_port}")).await {
            let app6 = app.clone();
            tokio::spawn(async move {
                let _ = axum::serve(ipv6, app6).await;
            });
        }
    }
    axum::serve(listener, app).await.expect("server error");
}

async fn cors_middleware(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{Method, header};
    if request.method() == Method::OPTIONS
        && request
            .headers()
            .contains_key("access-control-request-method")
    {
        let mut response = axum::response::Response::new(axum::body::Body::empty());
        *response.status_mut() = axum::http::StatusCode::NO_CONTENT;
        let headers = response.headers_mut();
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            axum::http::HeaderValue::from_static("*"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            axum::http::HeaderValue::from_static("*"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            axum::http::HeaderValue::from_static("*"),
        );
        return response;
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    response
}