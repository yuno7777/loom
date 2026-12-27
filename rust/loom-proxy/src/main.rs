use loom_proxy::build_router;
use loom_proxy::config::ProxyConfig;
use loom_proxy::proxy::ProxyState;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

async fn shutdown_signal(state: Arc<ProxyState>) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => tracing::info!("Received SIGINT; beginning graceful drain"),
        _ = terminate => tracing::info!("Received SIGTERM; beginning graceful drain"),
    }

    // Flip /readyz to 503 immediately so load balancers stop routing new traffic.
    state.begin_drain();
}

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
    let grace_secs = cfg.shutdown_grace_secs;
    let state = ProxyState::from_config(cfg).await;
    let app = build_router(Arc::clone(&state));

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!(%addr, "loom-proxy listening");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind loom-proxy port");

    let drain_state = Arc::clone(&state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(drain_state))
        .await
        .expect("loom-proxy server error");

    let drained = state
        .task_tracker
        .wait_zero(Duration::from_secs(grace_secs))
        .await;
    if drained {
        tracing::info!("All in-flight HTTP/SSE tasks drained cleanly; exiting");
    } else {
        tracing::warn!(
            remaining = state.task_tracker.active(),
            grace_secs,
            "Graceful shutdown deadline reached with remaining active tasks"
        );
    }
}
