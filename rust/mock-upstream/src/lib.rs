pub mod chaos;
pub mod sse;

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

use crate::chaos::ChaosState;
use crate::sse::{build_json_response, build_sse_response, ChatCompletionRequest};

#[derive(Debug, Deserialize)]
struct ProfileUpdateRequest {
    profile: String,
}

pub fn build_router(state: Arc<ChaosState>) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/models", get(list_models))
        .route("/metrics", get(prometheus_metrics))
        .route("/healthz", get(healthz))
        .route("/admin/profile", post(update_profile))
        .with_state(state)
}

async fn healthz(State(state): State<Arc<ChaosState>>) -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "active_profile": state.active_profile_name(),
    }))
}

async fn list_models() -> impl IntoResponse {
    Json(json!({
        "object": "list",
        "data": [
            {"id": "loom-local-small-8b", "object": "model", "owned_by": "mock-upstream"},
            {"id": "loom-local-medium-32b", "object": "model", "owned_by": "mock-upstream"},
            {"id": "loom-frontier-reasoning", "object": "model", "owned_by": "mock-upstream"}
        ]
    }))
}

async fn prometheus_metrics() -> impl IntoResponse {
    let body = "# HELP vllm:gpu_cache_usage_perc Mock GPU KV-cache utilization\n\
# TYPE vllm:gpu_cache_usage_perc gauge\n\
vllm:gpu_cache_usage_perc 0.18\n\
# HELP vllm:num_requests_waiting Mock waiting queue depth\n\
# TYPE vllm:num_requests_waiting gauge\n\
vllm:num_requests_waiting 0\n";
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        body,
    )
}

async fn embeddings(Json(req): Json<Value>) -> impl IntoResponse {
    let model = req
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("text-embedding-3-small");
    Json(json!({
        "object": "list",
        "model": model,
        "data": [{
            "object": "embedding",
            "index": 0,
            "embedding": [0.012, -0.034, 0.056, 0.078]
        }],
        "usage": {"prompt_tokens": 8, "total_tokens": 8}
    }))
}

async fn update_profile(
    State(state): State<Arc<ChaosState>>,
    Json(req): Json<ProfileUpdateRequest>,
) -> impl IntoResponse {
    match state.set_active_profile(&req.profile) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "status": "updated",
                "active_profile": state.active_profile_name(),
            })),
        )
            .into_response(),
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response(),
    }
}

async fn chat_completions(
    State(state): State<Arc<ChaosState>>,
    headers: HeaderMap,
    Json(req): Json<ChatCompletionRequest>,
) -> Response {
    let tier_hdr = headers
        .get("x-loom-target-tier")
        .and_then(|v| v.to_str().ok());
    let tier = ChaosState::infer_tier(tier_hdr, &req.model);
    let profile = state.profile_for_tier(tier);

    let force_status = headers
        .get("x-mock-force-status")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u16>().ok());
    let force_tier = headers
        .get("x-mock-force-tier")
        .and_then(|v| v.to_str().ok());
    let force_fault = headers
        .get("x-mock-force-fault")
        .and_then(|v| v.to_str().ok());

    if let Some(err_status) = state.maybe_inject_error(tier, &profile, force_status, force_tier) {
        let err_type = if err_status == StatusCode::TOO_MANY_REQUESTS {
            "rate_limit_exceeded"
        } else if err_status.as_u16() == 529 {
            "overloaded_error"
        } else {
            "upstream_bad_gateway"
        };
        return (
            err_status,
            Json(json!({
                "error": {
                    "message": format!("mock-upstream injected {err_status} on tier {tier}"),
                    "type": err_type,
                    "tier": tier
                }
            })),
        )
            .into_response();
    }

    let has_tools = req.tools.as_ref().is_some_and(|t| !t.is_empty());
    let plan = state.plan_request(&profile, has_tools, force_fault);

    if req.stream {
        build_sse_response(&req, tier, &profile, &plan)
    } else {
        build_json_response(&req, tier, &profile, &plan).await
    }
}
