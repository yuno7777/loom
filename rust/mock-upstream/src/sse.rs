use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::chaos::TierChaosProfile;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: Value,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChatCompletionRequest {
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub stream: bool,
    pub max_tokens: Option<usize>,
    pub temperature: Option<f32>,
}

fn default_model() -> String {
    "loom-local-small-8b".to_string()
}

pub fn estimate_prompt_tokens(messages: &[ChatMessage]) -> usize {
    let chars: usize = messages
        .iter()
        .map(|m| match &m.content {
            Value::String(s) => s.len(),
            other => other.to_string().len(),
        })
        .sum();
    (chars / 4).max(8)
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub async fn build_json_response(
    req: &ChatCompletionRequest,
    tier: &str,
    profile: &TierChaosProfile,
) -> Response {
    if profile.ttft_ms > 0 {
        tokio::time::sleep(Duration::from_millis(profile.ttft_ms)).await;
    }

    let prompt_tokens = estimate_prompt_tokens(&req.messages);
    let completion_tokens = req
        .max_tokens
        .map(|m| m.min(profile.tokens_per_response))
        .unwrap_or(profile.tokens_per_response)
        .max(1);

    let last_user_snippet = req
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .and_then(|m| m.content.as_str())
        .map(|s| s.chars().take(64).collect::<String>())
        .unwrap_or_else(|| "request".to_string());

    let content = format!("[mock-upstream:{tier}] Deterministic response for: {last_user_snippet}");

    let payload = json!({
        "id": format!("chatcmpl-{}", Uuid::new_v4().simple()),
        "object": "chat.completion",
        "created": unix_timestamp(),
        "model": req.model,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": content
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens
        }
    });

    (StatusCode::OK, axum::Json(payload)).into_response()
}

pub fn build_sse_response(
    req: &ChatCompletionRequest,
    tier: &str,
    profile: &TierChaosProfile,
) -> Response {
    let completion_id = format!("chatcmpl-{}", Uuid::new_v4().simple());
    let created = unix_timestamp();
    let model = req.model.clone();
    let tier_owned = tier.to_string();
    let prompt_tokens = estimate_prompt_tokens(&req.messages);
    let token_count = req
        .max_tokens
        .map(|m| m.min(profile.tokens_per_response))
        .unwrap_or(profile.tokens_per_response)
        .max(1);
    let ttft_ms = profile.ttft_ms;
    let itl_ms = profile.itl_ms;

    // State machine: 0..token_count -> emit token chunk; token_count -> emit stop+usage; token_count+1 -> [DONE]
    let total_steps = token_count + 2;
    let event_stream = stream::unfold(0usize, move |step| {
        let completion_id = completion_id.clone();
        let model = model.clone();
        let tier_owned = tier_owned.clone();
        async move {
            if step >= total_steps {
                return None;
            }
            if step == 0 && ttft_ms > 0 {
                tokio::time::sleep(Duration::from_millis(ttft_ms)).await;
            } else if step > 0 && step < token_count && itl_ms > 0 {
                tokio::time::sleep(Duration::from_millis(itl_ms)).await;
            }

            let line = if step < token_count {
                let piece = if step == 0 {
                    format!("[{tier_owned}] tok_{step} ")
                } else {
                    format!("tok_{step} ")
                };
                let chunk = json!({
                    "id": completion_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "delta": { "content": piece },
                        "finish_reason": Value::Null
                    }]
                });
                format!("data: {chunk}\n\n")
            } else if step == token_count {
                let chunk = json!({
                    "id": completion_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": prompt_tokens,
                        "completion_tokens": token_count,
                        "total_tokens": prompt_tokens + token_count
                    }
                });
                format!("data: {chunk}\n\n")
            } else {
                "data: [DONE]\n\n".to_string()
            };

            Some((Ok::<String, Infallible>(line), step + 1))
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(event_stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
