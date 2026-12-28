pub mod auth;
pub mod billing;
pub mod cache;
pub mod cancel;
pub mod circuit_breaker;
pub mod config;
pub mod cost;
pub mod distributed;
pub mod edge_guard;
pub mod egress;
pub mod engine_probe;
pub mod fast_router;
pub mod mcp;
pub mod metrics;
pub mod otel;
pub mod providers;
pub mod proxy;
pub mod router_client;
pub mod security;
pub mod sigv4;
pub mod sse;
pub mod store;
pub mod tls;
pub mod tokenizer;
pub mod types;

use axum::routing::{get, post};
use axum::Router;
use std::sync::Arc;

use crate::auth::build_cors_layer;
use crate::mcp::{mcp_tools_call, mcp_tools_list};
use crate::proxy::{
    admin_audit_log, admin_cache_purge, admin_decide_explain, admin_get_router_weights,
    admin_list_keys, admin_policy, admin_policy_history, admin_policy_validate,
    admin_providers_health, admin_reload_policy, admin_research_stats, admin_revoke_key,
    admin_rotate_key, admin_traces, admin_update_router_weights, chat_completions, embeddings,
    healthz, list_models, metrics_handler, readyz, responses, ProxyState,
};

pub fn build_router(state: Arc<ProxyState>) -> Router {
    let cors = build_cors_layer(&state.cors_allowed_origins);
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/models", get(list_models))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/responses", post(responses))
        .route("/v1/mcp/tools/list", post(mcp_tools_list))
        .route("/v1/mcp/tools/call", post(mcp_tools_call))
        .route("/admin/keys", get(admin_list_keys))
        .route("/admin/keys/revoke", post(admin_revoke_key))
        .route("/admin/keys/rotate", post(admin_rotate_key))
        .route("/admin/audit", get(admin_audit_log))
        .route("/admin/reload", post(admin_reload_policy))
        .route("/admin/policy", get(admin_policy))
        .route("/admin/policy/history", get(admin_policy_history))
        .route("/admin/policy/validate", post(admin_policy_validate))
        .route("/admin/providers/health", get(admin_providers_health))
        .route("/admin/research/stats", get(admin_research_stats))
        .route(
            "/admin/router/weights",
            get(admin_get_router_weights).post(admin_update_router_weights),
        )
        .route("/admin/traces", get(admin_traces))
        .route("/admin/cache/purge", post(admin_cache_purge))
        .route("/admin/decide/explain", post(admin_decide_explain))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics_handler))
        .layer(cors)
        .with_state(state)
}
