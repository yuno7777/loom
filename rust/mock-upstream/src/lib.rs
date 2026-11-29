pub mod chaos;
pub mod sse;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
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

    if let Some(err_status) = state.maybe_inject_error(tier, &profile, force_status, force_tier) {
        let err_type = if err_status == StatusCode::TOO_MANY_REQUESTS {
            "rate_limit_exceeded"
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

    if req.stream {
        build_sse_response(&req, tier, &profile)
    } else {
        build_json_response(&req, tier, &profile).await
    }
}
