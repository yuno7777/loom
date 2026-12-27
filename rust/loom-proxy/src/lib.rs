pub mod auth;
pub mod cache;
pub mod cancel;
pub mod circuit_breaker;
pub mod config;
pub mod cost;
pub mod edge_guard;
pub mod engine_probe;
pub mod fast_router;
pub mod metrics;
pub mod providers;
pub mod proxy;
pub mod router_client;
pub mod security;
pub mod sse;
pub mod types;

use axum::routing::{get, post};
use axum::Router;
use std::sync::Arc;

use crate::auth::build_cors_layer;
use crate::proxy::{
    admin_audit_log, admin_revoke_key, admin_rotate_key, chat_completions, embeddings, healthz,
    list_models, metrics_handler, readyz, responses, ProxyState,
};

pub fn build_router(state: Arc<ProxyState>) -> Router {
    let cors = build_cors_layer(&state.cors_allowed_origins);
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/models", get(list_models))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/responses", post(responses))
        .route("/admin/keys/revoke", post(admin_revoke_key))
        .route("/admin/keys/rotate", post(admin_rotate_key))
        .route("/admin/audit", get(admin_audit_log))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics_handler))
        .layer(cors)
        .with_state(state)
}
