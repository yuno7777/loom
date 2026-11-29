use loom_proxy::build_router;
use loom_proxy::config::ProxyConfig;
use loom_proxy::proxy::ProxyState;
use std::net::SocketAddr;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,loom_proxy=info")),
        )
        .init();

    let cfg = ProxyConfig::from_env();
    let port = cfg.port;
    let state = ProxyState::from_config(cfg).await;
    let app = build_router(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!(%addr, "loom-proxy listening");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind loom-proxy port");
    axum::serve(listener, app)
        .await
        .expect("loom-proxy server error");
}
