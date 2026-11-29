use mock_upstream::build_router;
use mock_upstream::chaos::{ChaosConfig, ChaosState};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,mock_upstream=info")),
        )
        .init();

    let cfg_path = std::env::var("LOOM_CHAOS_PROFILE_PATH")
        .unwrap_or_else(|_| "configs/chaos_profile.yaml".to_string());
    let config = match ChaosConfig::from_file(&cfg_path) {
        Ok(c) => {
            tracing::info!(path = %cfg_path, active = %c.active_profile, "Loaded chaos profile");
            c
        }
        Err(e) => {
            tracing::warn!(path = %cfg_path, error = %e, "Falling back to built-in default chaos profile");
            ChaosConfig::fallback_default()
        }
    };

    let state = Arc::new(ChaosState::new(config));
    let app = build_router(state);

    let port: u16 = std::env::var("LOOM_UPSTREAM_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8081);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!(%addr, "mock-upstream listening");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind mock-upstream port");
    axum::serve(listener, app)
        .await
        .expect("mock-upstream server error");
}
