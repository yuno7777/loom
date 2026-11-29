pub mod cache;
pub mod cancel;
pub mod circuit_breaker;
pub mod config;
pub mod metrics;
pub mod proxy;
pub mod router_client;
pub mod types;

use axum::routing::{get, post};
use axum::Router;
use std::sync::Arc;
use tower_http::cors::CorsLayer;

use crate::proxy::{chat_completions, healthz, metrics_handler, ProxyState};

pub fn build_router(state: Arc<ProxyState>) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics_handler))
        .layer(CorsLayer::permissive())
        .with_state(state)
}
