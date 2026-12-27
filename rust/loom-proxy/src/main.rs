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

#[cfg(unix)]
fn spawn_sighup_reloader(state: Arc<ProxyState>) {
    tokio::spawn(async move {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        {
            while sig.recv().await.is_some() {
                match state.reload_policy_from_disk() {
                    Ok(ver) => {
                        tracing::info!(policy_version = %ver, "Hot-reloaded routing policy on SIGHUP")
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "Failed to hot-reload routing policy on SIGHUP; preserving active policy")
                    }
                }
            }
        }
    });
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,loom_proxy=info"));
    let json_logs = std::env::var("LOOM_LOG_FORMAT")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("json"));
    if json_logs {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

#[tokio::main]
async fn main() {
    init_tracing();

    let cfg = ProxyConfig::from_env();
    let port = cfg.port;
    let grace_secs = cfg.shutdown_grace_secs;
    let state = ProxyState::from_config(cfg).await;

    #[cfg(unix)]
    spawn_sighup_reloader(Arc::clone(&state));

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
