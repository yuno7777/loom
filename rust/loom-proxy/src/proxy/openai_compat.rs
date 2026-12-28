use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::KeyRole;
use crate::security::redact_secrets;
use crate::types::CachedPayload;

use super::state::{is_truthy_header, openai_error_response, ProxyState};

pub async fn list_models(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    let tenant = match state
        .auth
        .authenticate_headers(&headers, KeyRole::Inference)
    {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };

    let mut data = vec![json!({
        "id": "auto",
        "object": "model",
        "created": 1700000000,
        "owned_by": "loom-router",
        "loom_virtual_alias": true
    })];

    let policy = state.current_policy();
    let mut tier_names: Vec<&String> = policy.tiers.keys().collect();
    tier_names.sort();
    for tier_name in tier_names {
        if !tenant.allows_tier(tier_name) {
            continue;
        }
        if let Some(tcfg) = policy.tiers.get(tier_name) {
            data.push(json!({
                "id": tcfg.model_id,
                "object": "model",
                "created": 1700000000,
                "owned_by": tcfg.provider.as_deref().unwrap_or("loom"),
                "loom_tier": tier_name,
                "loom_capabilities": {
                    "context_window": tcfg.context_window,
                    "vision": tcfg.supports_vision,
                    "audio": tcfg.supports_audio,
                    "tools": tcfg.supports_tools,
                    "json_schema": tcfg.supports_json_schema
                },
                "loom_pricing_per_1m_usd": {
                    "input": tcfg.input_cost_per_1m_usd,
                    "output": tcfg.output_cost_per_1m_usd
                }
            }));
        }
    }

    (
        StatusCode::OK,
        Json(json!({ "object": "list", "data": data })),
    )
        .into_response()
}

/// `POST /v1/embeddings` with exact tenant-namespaced BLAKE3 caching and upstream failover (LOOM-PROVIDER-005).
pub async fn embeddings(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let request_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let tenant = match state
        .auth
        .authenticate_headers(&headers, KeyRole::Inference)
    {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };

    let raw_body = match axum::body::to_bytes(body, state.max_body_bytes).await {
        Ok(b) => b,
        Err(_) => {
            return openai_error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Embeddings payload exceeds maximum body size.",
                "invalid_request_error",
                "payload_too_large",
                &request_id,
            );
        }
    };
    let val: Value = match serde_json::from_slice(&raw_body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid embeddings JSON: {e}"),
                "invalid_request_error",
                "invalid_json",
                &request_id,
            );
        }
    };

    let policy = state.current_policy();
    let providers = state.current_providers();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"loom:v2:emb|");
    hasher.update(tenant.cache_namespace.as_bytes());
    hasher.update(b"|");
    hasher.update(&raw_body);
    let cache_key = format!(
        "loom:v2:{}:emb:{}",
        tenant.cache_namespace,
        hasher.finalize().to_hex()
    );
    let bypass = is_truthy_header(&headers, "x-loom-cache-bypass");

    if !bypass && policy.cache.enabled {
        if let Ok(Some(cached)) = state.cache.get_full(&cache_key).await {
            state.metrics.cache_hits_total.inc();
            let mut resp = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(cached.json_body.unwrap_or_else(|| "{}".into())))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            resp.headers_mut().insert(
                HeaderName::from_static("x-loom-cache"),
                HeaderValue::from_static("HIT"),
            );
            if let Ok(rid) = HeaderValue::from_str(&request_id) {
                resp.headers_mut()
                    .insert(HeaderName::from_static("x-request-id"), rid);
            }
            return resp;
        }
    }

    // Forward to first configured tier's /v1/embeddings base
    let target_tier = policy
        .tiers
        .get("local_small")
        .or_else(|| policy.tiers.values().next());
    let Some(tcfg) = target_tier else {
        return openai_error_response(
            StatusCode::BAD_GATEWAY,
            "No upstream tier configured for embeddings.",
            "upstream_unavailable",
            "no_upstream",
            &request_id,
        );
    };
    let emb_url = tcfg
        .upstream_url
        .replace("/v1/chat/completions", "/v1/embeddings");
    let prov = providers
        .get_provider(tcfg.provider.as_deref().unwrap_or("default"))
        .unwrap();
    let mut rb = prov
        .http
        .post(&emb_url)
        .header("x-request-id", &request_id)
        .json(&val);
    if let Some(ref key) = prov.api_key {
        rb = rb.header("authorization", format!("Bearer {}", key.expose()));
    }
    match rb.send().await {
        Ok(up) => {
            let status = up.status();
            let bytes = up.bytes().await.unwrap_or_default();
            if status.is_success() && !bypass && policy.cache.enabled {
                if let Ok(s) = std::str::from_utf8(&bytes) {
                    let emb_prefix = format!("loom:v2:{}:emb:prefix", tenant.cache_namespace);
                    let keys = crate::cache::CacheKeys {
                        full_key: cache_key,
                        prefix_key: emb_prefix.clone(),
                        prefix_keys: vec![emb_prefix],
                        affinity_hash: 0,
                    };
                    let payload = CachedPayload {
                        tier: "embeddings".into(),
                        is_stream: false,
                        json_body: Some(s.to_string()),
                        sse_chunks: None,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                    };
                    let _ = state.cache.put_full_and_prefix(&keys, &payload).await;
                }
            }
            let mut resp = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            resp.headers_mut().insert(
                HeaderName::from_static("x-loom-cache"),
                HeaderValue::from_static(if bypass { "BYPASS" } else { "MISS" }),
            );
            resp
        }
        Err(e) => openai_error_response(
            StatusCode::BAD_GATEWAY,
            &format!(
                "Embeddings upstream error: {}",
                redact_secrets(&e.to_string())
            ),
            "upstream_unavailable",
            "upstream_error",
            &request_id,
        ),
    }
}

/// `POST /v1/responses` stateless pass-through for OpenAI Responses API (LOOM-PROVIDER-005).
pub async fn responses(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let request_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if let Err(resp) = state
        .auth
        .authenticate_headers(&headers, KeyRole::Inference)
    {
        return *resp;
    }

    let raw_body = match axum::body::to_bytes(body, state.max_body_bytes).await {
        Ok(b) => b,
        Err(_) => {
            return openai_error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Responses payload exceeds maximum body size.",
                "invalid_request_error",
                "payload_too_large",
                &request_id,
            );
        }
    };
    let val: Value = match serde_json::from_slice(&raw_body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid Responses JSON: {e}"),
                "invalid_request_error",
                "invalid_json",
                &request_id,
            );
        }
    };

    let policy = state.current_policy();
    let providers = state.current_providers();
    let target_tier = policy
        .tiers
        .get(&policy.baseline_tier)
        .or_else(|| policy.tiers.values().next());
    let Some(tcfg) = target_tier else {
        return openai_error_response(
            StatusCode::BAD_GATEWAY,
            "No upstream tier configured for /v1/responses.",
            "upstream_unavailable",
            "no_upstream",
            &request_id,
        );
    };
    let resp_url = tcfg
        .upstream_url
        .replace("/v1/chat/completions", "/v1/responses");
    let prov = providers
        .get_provider(tcfg.provider.as_deref().unwrap_or("default"))
        .unwrap();
    let mut rb = prov
        .http
        .post(&resp_url)
        .header("x-request-id", &request_id)
        .json(&val);
    if let Some(ref key) = prov.api_key {
        rb = rb.header("authorization", format!("Bearer {}", key.expose()));
    }
    let wants_stream = val.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    match rb.send().await {
        Ok(up) => {
            let status = up.status();
            let ct = up
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            if wants_stream && status.is_success() {
                if ct.contains("text/event-stream") {
                    let stream = up.bytes_stream();
                    return Response::builder()
                        .status(status)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .header(header::CACHE_CONTROL, "no-cache")
                        .header("x-request-id", request_id)
                        .body(Body::from_stream(stream))
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
                }
                // Synthesize canonical OpenAI Responses API SSE events if upstream returned JSON
                let bytes = up.bytes().await.unwrap_or_default();
                let resp_json: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                let resp_id = resp_json
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("resp_loom");
                let text = resp_json
                    .get("output_text")
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        resp_json
                            .pointer("/output/0/content/0/text")
                            .and_then(|v| v.as_str())
                    })
                    .unwrap_or("");
                let sse_body = format!(
                    "event: response.created\ndata: {}\n\nevent: response.output_text.delta\ndata: {}\n\nevent: response.output_text.done\ndata: {}\n\nevent: response.completed\ndata: {}\n\n",
                    json!({"type": "response.created", "response": {"id": resp_id, "status": "in_progress"}}),
                    json!({"type": "response.output_text.delta", "delta": text}),
                    json!({"type": "response.output_text.done", "text": text}),
                    json!({"type": "response.completed", "response": resp_json}),
                );
                return Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .header(header::CACHE_CONTROL, "no-cache")
                    .header("x-request-id", request_id)
                    .body(Body::from(sse_body))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            let bytes = up.bytes().await.unwrap_or_default();
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, ct)
                .header("x-request-id", request_id)
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(e) => openai_error_response(
            StatusCode::BAD_GATEWAY,
            &format!(
                "Responses upstream error: {}",
                redact_secrets(&e.to_string())
            ),
            "upstream_unavailable",
            "upstream_error",
            &request_id,
        ),
    }
}
