use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::chaos::{RequestChaosPlan, StreamFault, TierChaosProfile};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default)]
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
    #[serde(default)]
    pub tools: Option<Vec<Value>>,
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
    plan: &RequestChaosPlan,
) -> Response {
    if plan.ttft_ms > 0 {
        tokio::time::sleep(Duration::from_millis(plan.ttft_ms)).await;
    }

    let prompt_tokens = estimate_prompt_tokens(&req.messages);
    let completion_tokens = req
        .max_tokens
        .map(|m| m.min(profile.tokens_per_response))
        .unwrap_or(profile.tokens_per_response)
        .max(1);

    if plan.emit_tool_calls {
        let tool_name = req
            .tools
            .as_ref()
            .and_then(|ts| ts.first())
            .and_then(|t| t.pointer("/function/name"))
            .and_then(|v| v.as_str())
            .unwrap_or("lookup_docs");
        let payload = json!({
            "id": format!("chatcmpl-{}", Uuid::new_v4().simple()),
            "object": "chat.completion",
            "created": unix_timestamp(),
            "model": req.model,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": Value::Null,
                    "tool_calls": [{
                        "id": format!("call_{}", &Uuid::new_v4().simple().to_string()[..8]),
                        "type": "function",
                        "function": {
                            "name": tool_name,
                            "arguments": "{\"query\":\"loom\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": prompt_tokens,
                "completion_tokens": completion_tokens,
                "total_tokens": prompt_tokens + completion_tokens
            }
        });
        return (StatusCode::OK, axum::Json(payload)).into_response();
    }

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
    plan: &RequestChaosPlan,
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
    let ttft_ms = plan.ttft_ms;
    let itl_ms = plan.itl_ms;
    let fault = plan.stream_fault.clone();
    let emit_tool_calls = plan.emit_tool_calls;
    let first_tool_name = req
        .tools
        .as_ref()
        .and_then(|ts| ts.first())
        .and_then(|t| t.pointer("/function/name"))
        .and_then(|v| v.as_str())
        .unwrap_or("lookup_docs")
        .to_string();

    let total_steps = token_count + 2;
    let event_stream = stream::unfold(0usize, move |step| {
        let completion_id = completion_id.clone();
        let model = model.clone();
        let tier_owned = tier_owned.clone();
        let fault = fault.clone();
        let first_tool_name = first_tool_name.clone();
        async move {
            if step >= total_steps {
                return None;
            }
            if step == 0 && ttft_ms > 0 {
                tokio::time::sleep(Duration::from_millis(ttft_ms)).await;
            } else if step > 0 && step < token_count && itl_ms > 0 {
                tokio::time::sleep(Duration::from_millis(itl_ms)).await;
            }

            // Inject Chaos v2 streaming faults deterministically (LOOM-REL-005)
            match fault {
                StreamFault::PreFirstTokenAbort => {
                    return Some((
                        Err::<String, std::io::Error>(std::io::Error::new(
                            std::io::ErrorKind::ConnectionReset,
                            "chaos_v2 pre_first_token_abort",
                        )),
                        total_steps,
                    ));
                }
                StreamFault::MidStreamAbortAfter { tokens } if step >= tokens => {
                    return Some((
                        Err::<String, std::io::Error>(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "chaos_v2 mid_stream_abort",
                        )),
                        total_steps,
                    ));
                }
                StreamFault::MalformedSse if step == 1.min(token_count.saturating_sub(1)) => {
                    return Some((Ok("data: {corrupt_json_frame\n\n".to_string()), total_steps));
                }
                StreamFault::ErrorIn200Sse { after_tokens } if step == after_tokens => {
                    let err = json!({
                        "error": {
                            "message": format!("chaos_v2 HTTP 200 SSE error on tier {tier_owned}"),
                            "type": "upstream_overload",
                            "code": "chaos_stream_error"
                        }
                    });
                    return Some((Ok(format!("event: error\ndata: {err}\n\n")), total_steps));
                }
                _ => {}
            }

            if emit_tool_calls {
                let line = if step == 0 {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "role": "assistant",
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_mock_0",
                                    "type": "function",
                                    "function": { "name": first_tool_name, "arguments": "{\"query\":" }
                                }]
                            },
                            "finish_reason": Value::Null
                        }]
                    });
                    format!("data: {chunk}\n\n")
                } else if step == 1 {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "function": { "arguments": "\"loom\"}" }
                                }]
                            },
                            "finish_reason": Value::Null
                        }]
                    });
                    format!("data: {chunk}\n\n")
                } else if step == 2 {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": "tool_calls"
                        }],
                        "usage": {
                            "prompt_tokens": prompt_tokens,
                            "completion_tokens": 2,
                            "total_tokens": prompt_tokens + 2
                        }
                    });
                    format!("data: {chunk}\n\n")
                } else if step == 3 {
                    "data: [DONE]\n\n".to_string()
                } else {
                    return None;
                };
                return Some((Ok(line), step + 1));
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

            Some((Ok(line), step + 1))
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
