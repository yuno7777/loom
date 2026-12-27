pub mod auth;
pub mod cache;
pub mod cancel;
pub mod circuit_breaker;
pub mod config;
pub mod edge_guard;
pub mod metrics;
pub mod proxy;
pub mod router_client;
pub mod sse;
pub mod types;

use axum::routing::{get, post};
use axum::Router;
use std::sync::Arc;

use crate::auth::build_cors_layer;
use crate::proxy::{chat_completions, healthz, metrics_handler, readyz, ProxyState};

pub fn build_router(state: Arc<ProxyState>) -> Router {
    let cors = build_cors_layer(&state.cors_allowed_origins);
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics_handler))
        .layer(cors)
        .with_state(state)
}
