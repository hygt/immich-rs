use std::sync::Arc;

use immich_ml::MlEngine;
use immich_ml::http::{preload_from_env, router};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "immich_ml=info".into()),
        )
        .init();

    let host = std::env::var("IMMICH_HOST").unwrap_or_else(|_| "[::]".to_string());
    let port = std::env::var("IMMICH_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(3003);
    let engine = MlEngine::from_env();
    let preload_engine = Arc::clone(&engine);
    tokio::task::spawn_blocking(move || preload_from_env(&preload_engine));
    let app = router(engine);
    let listener = tokio::net::TcpListener::bind(format!("{host}:{port}"))
        .await
        .expect("failed to bind ML server");
    tracing::info!("Immich ML listening on {host}:{port}");
    axum::serve(listener, app).await.expect("ML server error");
}
