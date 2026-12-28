use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::Instrument;
use uuid::Uuid;

use crate::auth::{KeyRole, TenantContext};
use crate::billing::BillingEvent;
use crate::cache::{
    CacheControlDirectives, CacheHitSource, CacheLookupResult, CoalescedOutcome, SingleFlightSlot,
};
use crate::config::{DegradedSecurityMode, ProviderKind};
use crate::cost::{BudgetAction, CostLedgerEntry, UsageBreakdown};
use crate::edge_guard::screen_messages;
use crate::egress::{redact_egress_text, screen_tool_outputs, StreamEgressRedactor};
use crate::providers::{
    build_openai_payload_with_prompt_cache_key, translate_anthropic_response_to_openai,
    translate_bedrock_response_to_openai, translate_gemini_response_to_openai,
    translate_request_to_anthropic_with_cache, translate_request_to_bedrock_converse,
    translate_request_to_gemini_with_cache, CanonicalProviderError, RequiredCapabilities,
};
use crate::router_client::FeedbackPayload;
use crate::security::redact_secrets;
use crate::sigv4::sign_aws_sigv4;
use crate::sse::{ProviderStreamTranslator, SseStreamValidator};
use crate::types::{CachedPayload, ChatCompletionRequest};

use super::state::{
    attach_loom_headers, attach_loom_headers_with_privacy, build_candidate_chain,
    extract_or_mint_traceparent, flush_failover_hops, is_truthy_header, openai_error_response,
    InflightGuard, LoomHeaders, ProxyState,
};

pub(crate) fn extract_feedback_prompt(req: &ChatCompletionRequest) -> String {
    for msg in req.messages.iter().rev() {
        if msg.role.eq_ignore_ascii_case("user") {
            if let Value::String(s) = &msg.content {
                return s.clone();
            }
            if let Value::Array(parts) = &msg.content {
                let mut out = String::new();
                for p in parts {
                    if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                        if !out.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(t);
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        }
    }
    String::new()
}

pub async fn chat_completions(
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
        Err(mut resp) => {
            if let Ok(val) = HeaderValue::from_str(&request_id) {
                resp.headers_mut()
                    .insert(HeaderName::from_static("x-request-id"), val);
            }
            return *resp;
        }
    };

    let session_id = headers
        .get("x-loom-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let traceparent = extract_or_mint_traceparent(&headers);

    let span = tracing::info_span!(
        "chat_completions",
        request_id = %request_id,
        trace_id = %traceparent,
        tenant_id = %tenant.tenant_id,
        session_id = session_id.as_deref().unwrap_or(""),
        gen_ai.system = "loom"
    );

    chat_completions_inner(
        state,
        headers,
        body,
        request_id,
        traceparent,
        tenant,
        session_id,
    )
    .instrument(span)
    .await
}

async fn chat_completions_inner(
    state: Arc<ProxyState>,
    headers: HeaderMap,
    body: Body,
    request_id: String,
    traceparent: String,
    tenant: TenantContext,
    session_id: Option<String>,
) -> Response {
    let total_start = Instant::now();
    // Atomic snapshot for consistent zero-downtime hot reload (LOOM-RUST-011)
    let policy = state.current_policy();
    let providers = state.current_providers();
    let hide_cache_headers =
        policy.cache.hide_cache_headers_for_unprivileged && tenant.role != KeyRole::Admin;
    let total_deadline =
        total_start + Duration::from_millis(policy.timeouts.total_request_timeout_ms);

    // 0b. Overload shedding / global admission control (LOOM-RUST-008)
    let concurrency_permit = match Arc::clone(&state.concurrency_limiter).try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            state
                .metrics
                .requests_rejected_total
                .with_label_values(&["concurrency_limit"])
                .inc();
            let mut resp = openai_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Gateway concurrency limit exceeded; retry shortly.",
                "server_overloaded",
                "overloaded",
                &request_id,
            );
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            return resp;
        }
    };
    let task_guard = state.task_tracker.track();
    let inflight_guard =
        InflightGuard::new(Arc::clone(&state.metrics), task_guard, concurrency_permit);

    // 0c. Bounded body read with OpenAI JSON errors
    let raw_body = match axum::body::to_bytes(body, state.max_body_bytes).await {
        Ok(b) => b,
        Err(_) => {
            state
                .metrics
                .requests_rejected_total
                .with_label_values(&["body_too_large"])
                .inc();
            return openai_error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!(
                    "Request body exceeds maximum allowed size of {} bytes.",
                    state.max_body_bytes
                ),
                "invalid_request_error",
                "payload_too_large",
                &request_id,
            );
        }
    };

    let mut req: ChatCompletionRequest = match serde_json::from_slice(&raw_body) {
        Ok(r) => r,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid JSON request payload: {e}"),
                "invalid_request_error",
                "invalid_json",
                &request_id,
            );
        }
    };

    // Indirect prompt-injection boundary defense on role="tool" outputs (LOOM-SEC-011)
    let (tool_injection_flagged, _tool_inj_prob) = screen_tool_outputs(
        &req.messages,
        policy.cascade.injection_probability_threshold,
    );
    if tool_injection_flagged {
        state.metrics.indirect_tool_injections_total.inc();
        // Quarantine tool calling on follow-up turns when retrieved tool output attempts override
        req.extra.remove("tools");
        req.extra.remove("tool_choice");
    }

    let prompt_est = req.estimate_prompt_tokens();

    // 0d. Per-tenant RPM/TPM rate limiting — atomic Redis Lua cluster limit when distributed sync enabled,
    // failing open cleanly to local in-memory limiter (LOOM-SEC-008, LOOM-V4-006)
    let dist_rl = if state.distributed_sync.is_enabled() {
        state
            .distributed_sync
            .check_distributed_rate_limit(
                &tenant.tenant_id,
                prompt_est,
                tenant.rate_limit_rpm.unwrap_or(0),
                tenant.rate_limit_tpm.unwrap_or(0),
            )
            .await
    } else {
        None
    };
    let rl_decision = state.rate_limiter.check_and_consume(
        &tenant.tenant_id,
        tenant.rate_limit_rpm,
        tenant.rate_limit_tpm,
        prompt_est,
    );
    let dist_denied = dist_rl.is_some_and(|d| !d.allowed);
    if !rl_decision.allowed || dist_denied {
        state
            .metrics
            .requests_rejected_total
            .with_label_values(&["rate_limit"])
            .inc();
        let mut resp = openai_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Tenant rate limit (RPM/TPM) exceeded.",
            "rate_limit_error",
            "rate_limit_exceeded",
            &request_id,
        );
        let h = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&rl_decision.retry_after_secs.to_string()) {
            h.insert(header::RETRY_AFTER, v);
        }
        if let Ok(v) = HeaderValue::from_str(&rl_decision.limit_rpm.to_string()) {
            h.insert(HeaderName::from_static("x-ratelimit-limit-requests"), v);
        }
        h.insert(
            HeaderName::from_static("x-ratelimit-remaining-requests"),
            HeaderValue::from_static("0"),
        );
        return resp;
    }

    // 0e. Per-tenant real-time budget check (LOOM-COST-003)
    let budget_state = state.budget_ledger.evaluate_budget(
        &tenant.tenant_id,
        tenant.soft_budget_usd,
        tenant.max_budget_usd,
    );
    if budget_state == BudgetAction::HardLimitExceeded {
        state
            .metrics
            .budget_actions_total
            .with_label_values(&["hard_capped"])
            .inc();
        return openai_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Tenant budget hard cap exceeded.",
            "billing_error",
            "budget_exceeded",
            &request_id,
        );
    }

    // Tenant-scoped session cancellation (LOOM-SEC-004)
    let session_id_for_router = session_id.clone();
    let (cancel_guard, cancelled_prior) = state
        .cancel_registry
        .register(&tenant.tenant_id, session_id);
    if cancelled_prior {
        state.metrics.stale_requests_cancelled_total.inc();
    }
    let cancel_token = cancel_guard.token();

    let bypass_hdr_name = policy.cache.bypass_header.to_ascii_lowercase();
    let caller_bypass = is_truthy_header(&headers, &bypass_hdr_name);
    let cache_ctrl = CacheControlDirectives::parse(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
    );
    let allow_stochastic =
        policy.cache.cache_stochastic || is_truthy_header(&headers, "x-loom-cache-stochastic");
    let stochastic_bypass = req.is_explicitly_stochastic() && !allow_stochastic;

    let force_low_confidence =
        state.allow_test_hooks && is_truthy_header(&headers, "x-loom-test-force-low-confidence");

    // 1. Sub-ms edge prompt-injection pre-screen BEFORE cache lookup (LOOM-SEC-001)
    let edge_res = if policy.cascade.block_on_prompt_injection {
        screen_messages(
            &req.messages,
            policy.cascade.injection_probability_threshold,
        )
    } else {
        crate::edge_guard::EdgeGuardResult {
            probability: 0.0,
            suspicious: false,
            matched_signal: None,
        }
    };

    let cache_keys = state.cache.keys_v2(
        &tenant.cache_namespace,
        &policy.version,
        &policy.cache.safety_policy_epoch,
        &req,
    );

    let cache_read_bypass = caller_bypass
        || cache_ctrl.no_store
        || cache_ctrl.no_cache
        || stochastic_bypass
        || edge_res.suspicious;
    let cache_write_bypass =
        caller_bypass || cache_ctrl.no_store || stochastic_bypass || edge_res.suspicious;

    // 2. Bounded L1 TinyLFU + single-RTT pipelined Redis L2 + hierarchical prefix lookup (LOOM-CACHE-003, 005)
    let mut prefix_hit = false;
    let mut sticky_endpoint_url: Option<String> = None;
    let mut sf_leader = None;

    let mut cache_status: &'static str = if cache_read_bypass || !policy.cache.enabled {
        "BYPASS"
    } else {
        match state.cache.lookup_full_or_prefix(&cache_keys).await {
            Ok(CacheLookupResult::FullHit { payload, source }) => {
                state.metrics.cache_hits_total.inc();
                if source == CacheHitSource::L1 {
                    state.metrics.l1_cache_hits_total.inc();
                }
                let usage = UsageBreakdown {
                    prompt_tokens: payload.prompt_tokens,
                    completion_tokens: payload.completion_tokens,
                    ..UsageBreakdown::default()
                };
                let ledger = CostLedgerEntry::compute(
                    policy.tiers.get(&payload.tier),
                    policy.tiers.get(&policy.baseline_tier),
                    &usage,
                    true,
                    "cache",
                    0.0,
                    0.0,
                );
                state
                    .metrics
                    .cost_saved_usd_total
                    .inc_by(ledger.net_counterfactual_saved_usd);
                state
                    .metrics
                    .net_cost_saved_usd_total
                    .inc_by(ledger.net_counterfactual_saved_usd);
                let overhead_ms = total_start.elapsed().as_secs_f64() * 1000.0;
                state.metrics.proxy_overhead_ms.observe(overhead_ms);
                state
                    .metrics
                    .requests_total
                    .with_label_values(&[&payload.tier, "cache", "HIT", "200"])
                    .inc();

                let mut resp = if payload.is_stream {
                    let chunks = payload.sse_chunks.clone().unwrap_or_default();
                    let stream = futures::stream::iter(
                        chunks
                            .into_iter()
                            .map(|c| Ok::<Bytes, std::io::Error>(Bytes::from(c))),
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .header(header::CACHE_CONTROL, "no-cache")
                        .body(Body::from_stream(stream))
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                } else {
                    let body = payload
                        .json_body
                        .clone()
                        .unwrap_or_else(|| "{}".to_string());
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                };

                attach_loom_headers_with_privacy(
                    resp.headers_mut(),
                    LoomHeaders {
                        cache_status: "HIT",
                        tier: &payload.tier,
                        decision_source: "cache",
                        latency_ms: overhead_ms,
                        cost_saved_usd: ledger.net_counterfactual_saved_usd,
                        actual_cost_usd: 0.0,
                        decision_cost_usd: 0.0,
                        cost_status: "final",
                        request_id: &request_id,
                        budget_action: None,
                    },
                    hide_cache_headers,
                    Some(&traceparent),
                    Some(1.0),
                    None,
                );
                if !hide_cache_headers {
                    resp.headers_mut().insert(
                        HeaderName::from_static("x-loom-cache-layer"),
                        HeaderValue::from_static(match source {
                            CacheHitSource::L1 => "L1",
                            CacheHitSource::L2 => "L2",
                        }),
                    );
                }
                state.billing_sink.emit(BillingEvent {
                    timestamp_unix_ms: BillingEvent::now_unix_ms(),
                    request_id: request_id.clone(),
                    trace_id: Some(traceparent.clone()),
                    tenant_id: tenant.tenant_id.clone(),
                    tier: payload.tier.clone(),
                    model: policy
                        .tiers
                        .get(&payload.tier)
                        .map(|t| t.model_id.clone())
                        .unwrap_or_else(|| req.model.clone()),
                    provider: "cache".to_string(),
                    decision_source: "cache".to_string(),
                    decision_confidence: 1.0,
                    escalation_reason: None,
                    cache_status: "HIT".to_string(),
                    status_code: 200,
                    prompt_tokens: payload.prompt_tokens,
                    cached_read_tokens: payload.prompt_tokens,
                    cached_write_tokens: 0,
                    completion_tokens: payload.completion_tokens,
                    reasoning_tokens: 0,
                    actual_upstream_usd: 0.0,
                    decision_plane_usd: 0.0,
                    retry_wasted_usd: 0.0,
                    net_saved_usd: ledger.net_counterfactual_saved_usd,
                    latency_ms: overhead_ms,
                    failover_hops: 0,
                });
                return resp;
            }
            Ok(CacheLookupResult::PrefixHit {
                sticky_endpoint, ..
            }) => {
                state.metrics.cache_misses_total.inc();
                state.metrics.prefix_cache_hits_total.inc();
                prefix_hit = true;
                sticky_endpoint_url = sticky_endpoint;
                "MISS"
            }
            Ok(CacheLookupResult::Miss) => {
                state.metrics.cache_misses_total.inc();
                "MISS"
            }
            Err(e) => {
                tracing::warn!(error = %e, "Redis cache read failed; failing open");
                state.metrics.cache_errors_total.inc();
                "MISS"
            }
        }
    };

    // 2b. Single-Flight Request Coalescing on cold-cache miss (LOOM-CACHE-004)
    if !cache_read_bypass && !cache_write_bypass && policy.cache.enabled {
        match state
            .singleflight
            .try_join_or_lead(cache_keys.full_key.clone())
        {
            SingleFlightSlot::Leader(guard) => {
                sf_leader = Some(guard);
            }
            SingleFlightSlot::Follower(mut rx) => {
                let wait_outcome = loop {
                    if let Some(outcome) = rx.borrow().clone() {
                        break Some(outcome);
                    }
                    let rem = total_deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break None;
                    }
                    let step = tokio::select! {
                        _ = cancel_token.cancelled() => break None,
                        res = tokio::time::timeout(rem, rx.changed()) => res,
                    };
                    match step {
                        Ok(Ok(())) => continue,
                        _ => break None,
                    }
                };

                if let Some(CoalescedOutcome::Success(payload)) = wait_outcome {
                    state.metrics.singleflight_coalesced_total.inc();
                    state.metrics.cache_hits_total.inc();
                    let usage = UsageBreakdown {
                        prompt_tokens: payload.prompt_tokens,
                        completion_tokens: payload.completion_tokens,
                        ..UsageBreakdown::default()
                    };
                    let ledger = CostLedgerEntry::compute(
                        policy.tiers.get(&payload.tier),
                        policy.tiers.get(&policy.baseline_tier),
                        &usage,
                        true,
                        "singleflight",
                        0.0,
                        0.0,
                    );
                    state
                        .metrics
                        .cost_saved_usd_total
                        .inc_by(ledger.net_counterfactual_saved_usd);
                    state
                        .metrics
                        .net_cost_saved_usd_total
                        .inc_by(ledger.net_counterfactual_saved_usd);
                    let overhead_ms = total_start.elapsed().as_secs_f64() * 1000.0;
                    state.metrics.proxy_overhead_ms.observe(overhead_ms);
                    state
                        .metrics
                        .requests_total
                        .with_label_values(&[&payload.tier, "singleflight", "COALESCED", "200"])
                        .inc();

                    let mut resp = if payload.is_stream {
                        let chunks = payload.sse_chunks.clone().unwrap_or_default();
                        let stream = futures::stream::iter(
                            chunks
                                .into_iter()
                                .map(|c| Ok::<Bytes, std::io::Error>(Bytes::from(c))),
                        );
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .header(header::CACHE_CONTROL, "no-cache")
                            .body(Body::from_stream(stream))
                            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                    } else {
                        let body = payload
                            .json_body
                            .clone()
                            .unwrap_or_else(|| "{}".to_string());
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(body))
                            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                    };
                    attach_loom_headers_with_privacy(
                        resp.headers_mut(),
                        LoomHeaders {
                            cache_status: "COALESCED",
                            tier: &payload.tier,
                            decision_source: "singleflight",
                            latency_ms: overhead_ms,
                            cost_saved_usd: ledger.net_counterfactual_saved_usd,
                            actual_cost_usd: 0.0,
                            decision_cost_usd: 0.0,
                            cost_status: "final",
                            request_id: &request_id,
                            budget_action: None,
                        },
                        hide_cache_headers,
                        Some(&traceparent),
                        Some(1.0),
                        None,
                    );
                    state.billing_sink.emit(BillingEvent {
                        timestamp_unix_ms: BillingEvent::now_unix_ms(),
                        request_id: request_id.clone(),
                        trace_id: Some(traceparent.clone()),
                        tenant_id: tenant.tenant_id.clone(),
                        tier: payload.tier.clone(),
                        model: policy
                            .tiers
                            .get(&payload.tier)
                            .map(|t| t.model_id.clone())
                            .unwrap_or_else(|| req.model.clone()),
                        provider: "singleflight".to_string(),
                        decision_source: "singleflight".to_string(),
                        decision_confidence: 1.0,
                        escalation_reason: None,
                        cache_status: "COALESCED".to_string(),
                        status_code: 200,
                        prompt_tokens: payload.prompt_tokens,
                        cached_read_tokens: payload.prompt_tokens,
                        cached_write_tokens: 0,
                        completion_tokens: payload.completion_tokens,
                        reasoning_tokens: 0,
                        actual_upstream_usd: 0.0,
                        decision_plane_usd: 0.0,
                        retry_wasted_usd: 0.0,
                        net_saved_usd: ledger.net_counterfactual_saved_usd,
                        latency_ms: overhead_ms,
                        failover_hops: 0,
                    });
                    return resp;
                }
                // Leader failed/cancelled: cleanly fall through and execute independently
            }
        }
    }

    // 3. Control Plane 3-tier decision cascade (or explicit model pin / embedded Rust router)
    let decide_start = Instant::now();
    let remaining_for_decide = total_deadline.saturating_duration_since(Instant::now());
    let pinned_tier: Option<String> = if !req.model.eq_ignore_ascii_case("auto")
        && !req.model.eq_ignore_ascii_case("loom-auto")
    {
        if policy.tiers.contains_key(&req.model) {
            Some(req.model.clone())
        } else {
            policy
                .tiers
                .iter()
                .find(|(_, cfg)| cfg.model_id == req.model)
                .map(|(tier_name, _)| tier_name.clone())
        }
    } else {
        None
    };
    let mut decision = if let Some(pinned) = pinned_tier {
        let guard = screen_messages(
            &req.messages,
            policy.cascade.injection_probability_threshold,
        );
        crate::types::BrainDecideResponse {
            tier: pinned,
            decision_source: "explicit_model_pin".to_string(),
            confidence: 1.0,
            blocked: guard.suspicious && policy.cascade.block_on_prompt_injection,
            injection_probability: guard.probability,
            latency_ms: decide_start.elapsed().as_secs_f64() * 1000.0,
            escalated: false,
            escalation_reason: if guard.suspicious {
                Some("edge_guard_blocked".to_string())
            } else {
                None
            },
        }
    } else if state.embedded_router {
        crate::fast_router::decide_embedded_for_tenant(
            &req,
            policy.cascade.injection_probability_threshold,
            Some(&tenant.tenant_id),
        )
    } else {
        match state
            .router_client
            .decide(
                &req,
                &request_id,
                session_id_for_router.as_deref(),
                force_low_confidence,
                remaining_for_decide,
                &cancel_token,
            )
            .await
        {
            Ok(d) => d,
            Err(_) => {
                let status = StatusCode::from_u16(499).unwrap_or(StatusCode::REQUEST_TIMEOUT);
                state
                    .metrics
                    .requests_total
                    .with_label_values(&["cancelled", "safe_default", cache_status, "499"])
                    .inc();
                let mut resp = openai_error_response(
                    status,
                    "request cancelled by newer session request",
                    "request_cancelled",
                    "request_cancelled",
                    &request_id,
                );
                attach_loom_headers(
                    resp.headers_mut(),
                    LoomHeaders {
                        cache_status,
                        tier: "cancelled",
                        decision_source: "safe_default",
                        latency_ms: total_start.elapsed().as_secs_f64() * 1000.0,
                        cost_saved_usd: 0.0,
                        actual_cost_usd: 0.0,
                        decision_cost_usd: 0.0,
                        cost_status: "final",
                        request_id: &request_id,
                        budget_action: None,
                    },
                );
                return resp;
            }
        }
    };
    let decision_ms = decide_start.elapsed().as_secs_f64() * 1000.0;
    state.metrics.decision_latency_ms.observe(decision_ms);

    // Budget soft-limit downgrade: auto-downgrade frontier_reasoning -> local_medium (LOOM-COST-003)
    let mut budget_action_hdr: Option<&'static str> = None;
    if budget_state == BudgetAction::SoftLimitDowngrade
        && decision.tier == "frontier_reasoning"
        && policy.tiers.contains_key("local_medium")
    {
        decision.tier = "local_medium".to_string();
        budget_action_hdr = Some("downgraded");
        state
            .metrics
            .budget_actions_total
            .with_label_values(&["downgraded"])
            .inc();
    }

    let is_safe_default = decision.decision_source == "safe_default";
    if is_safe_default {
        cache_status = "BYPASS";
        match policy.cascade.degraded_security_mode {
            DegradedSecurityMode::StrictRegulated => {
                let overhead_ms = total_start.elapsed().as_secs_f64() * 1000.0;
                state.metrics.proxy_overhead_ms.observe(overhead_ms);
                state
                    .metrics
                    .requests_total
                    .with_label_values(&["blocked", "safe_default", "BYPASS", "503"])
                    .inc();
                let mut resp = openai_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Control plane unavailable under strict_regulated security policy.",
                    "service_unavailable",
                    "control_plane_unavailable",
                    &request_id,
                );
                attach_loom_headers(
                    resp.headers_mut(),
                    LoomHeaders {
                        cache_status: "BYPASS",
                        tier: "blocked",
                        decision_source: "safe_default",
                        latency_ms: overhead_ms,
                        cost_saved_usd: 0.0,
                        actual_cost_usd: 0.0,
                        decision_cost_usd: 0.0,
                        cost_status: "final",
                        request_id: &request_id,
                        budget_action: None,
                    },
                );
                return resp;
            }
            DegradedSecurityMode::BalancedProd if edge_res.suspicious => {
                let overhead_ms = total_start.elapsed().as_secs_f64() * 1000.0;
                state.metrics.proxy_overhead_ms.observe(overhead_ms);
                state
                    .metrics
                    .requests_total
                    .with_label_values(&["blocked", "edge_guard", "BYPASS", "400"])
                    .inc();
                let mut resp = (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": {
                            "message": "Request blocked by Loom edge safety guard while control plane is degraded.",
                            "type": "policy_violation",
                            "param": null,
                            "code": "prompt_injection_blocked",
                            "injection_probability": edge_res.probability
                        }
                    })),
                )
                    .into_response();
                attach_loom_headers(
                    resp.headers_mut(),
                    LoomHeaders {
                        cache_status: "BYPASS",
                        tier: "blocked",
                        decision_source: "edge_guard",
                        latency_ms: overhead_ms,
                        cost_saved_usd: 0.0,
                        actual_cost_usd: 0.0,
                        decision_cost_usd: 0.0,
                        cost_status: "final",
                        request_id: &request_id,
                        budget_action: None,
                    },
                );
                return resp;
            }
            _ => {}
        }
    }

    if decision.blocked && policy.cascade.block_on_prompt_injection {
        let overhead_ms = total_start.elapsed().as_secs_f64() * 1000.0;
        state.metrics.proxy_overhead_ms.observe(overhead_ms);
        state
            .metrics
            .requests_total
            .with_label_values(&["blocked", &decision.decision_source, cache_status, "400"])
            .inc();
        let mut resp = (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": {
                    "message": "Request blocked by Loom safety policy: suspected prompt injection.",
                    "type": "policy_violation",
                    "param": null,
                    "code": "prompt_injection_blocked",
                    "injection_probability": decision.injection_probability
                }
            })),
        )
            .into_response();
        attach_loom_headers(
            resp.headers_mut(),
            LoomHeaders {
                cache_status,
                tier: "blocked",
                decision_source: &decision.decision_source,
                latency_ms: overhead_ms,
                cost_saved_usd: 0.0,
                actual_cost_usd: 0.0,
                decision_cost_usd: 0.0,
                cost_status: "final",
                request_id: &request_id,
                budget_action: None,
            },
        );
        return resp;
    }

    // 4. Hard model capability & context-window filtering (LOOM-PROVIDER-004)
    let min_tier_hdr = headers.get("x-loom-min-tier").and_then(|v| v.to_str().ok());
    let region_hdr = headers.get("x-loom-region").and_then(|v| v.to_str().ok());
    let req_caps = RequiredCapabilities::from_request(&req, min_tier_hdr, region_hdr);

    let mut candidates: Vec<String> = build_candidate_chain(&policy, &decision.tier)
        .into_iter()
        .filter(|t| {
            tenant.allows_tier(t)
                && policy
                    .tiers
                    .get(t)
                    .is_some_and(|cfg| req_caps.tier_satisfies(t, cfg))
        })
        .collect();

    if candidates.is_empty() {
        state.metrics.capability_rejections_total.inc();
        return openai_error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "No eligible configured tier satisfies request capability, context-window, or quality-floor constraints.",
            "invalid_request_error",
            "capability_mismatch",
            &request_id,
        );
    }

    // Opt-in Production Speculative Small-Model Cascade (LOOM-V4-014):
    // When enabled via policy or `X-Loom-Speculative: true` on non-streaming requests routed to
    // a higher-cost tier, try `draft_tier` first and deterministically verify quality before returning.
    let speculative_requested = !req.stream
        && (policy.speculative_cascade.enabled || is_truthy_header(&headers, "x-loom-speculative"));
    let mut speculative_draft_active = false;
    let mut speculative_status_hdr: Option<&'static str> = None;
    let mut speculative_escalation_hop = false;
    if speculative_requested {
        let draft_tier = &policy.speculative_cascade.draft_tier;
        let escalate_tier = &policy.speculative_cascade.escalate_tier;
        let draft_eligible = candidates.first().map(|t| t.as_str()) != Some(draft_tier.as_str())
            && tenant.allows_tier(draft_tier)
            && policy
                .tiers
                .get(draft_tier)
                .is_some_and(|cfg| req_caps.tier_satisfies(draft_tier, cfg));
        if draft_eligible {
            candidates.retain(|t| t != draft_tier);
            if let Some(pos) = candidates.iter().position(|t| t == escalate_tier) {
                let esc = candidates.remove(pos);
                candidates.insert(0, esc);
            }
            candidates.insert(0, draft_tier.clone());
            speculative_draft_active = true;
        }
    }

    let should_write_cache = !cache_write_bypass && !is_safe_default && policy.cache.enabled;
    let inject_prompt_cache = prefix_hit || prompt_est >= policy.cache.prompt_cache_min_tokens;
    let gemini_cached_handle = headers
        .get("x-loom-gemini-cached-content")
        .and_then(|v| v.to_str().ok())
        .or_else(|| req.extra.get("cached_content").and_then(|v| v.as_str()))
        .map(|s| s.to_string());
    state.retry_budget.record_request();

    let mut failed_hops: Vec<(String, String)> = Vec::new();
    let mut upstream_total_ms = 0.0_f64;
    let mut retry_wasted_usd = 0.0_f64;

    let force_status_hdr = if state.allow_test_hooks {
        headers
            .get("x-mock-force-status")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
    } else {
        None
    };
    let force_tier_hdr = if state.allow_test_hooks {
        headers
            .get("x-mock-force-tier")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
    } else {
        None
    };

    for (attempt_idx, tier) in candidates.into_iter().enumerate() {
        let now = Instant::now();
        if now >= total_deadline {
            state
                .metrics
                .upstream_timeouts_total
                .with_label_values(&[&tier, "total_deadline"])
                .inc();
            break;
        }
        let remaining_budget = total_deadline.saturating_duration_since(now);

        if attempt_idx > 0 && !speculative_escalation_hop && !state.retry_budget.try_consume_retry()
        {
            state.metrics.retry_budget_exhausted_total.inc();
            break;
        }
        speculative_escalation_hop = false;

        let (maybe_permit, cb_state) = state.circuit_breakers.try_acquire(&tier);
        state
            .metrics
            .circuit_breaker_state
            .with_label_values(&[&tier])
            .set(cb_state.as_metric_value());

        let Some(permit) = maybe_permit else {
            failed_hops.push((tier, "circuit_open".to_string()));
            continue;
        };

        let Some(tier_cfg) = policy.tiers.get(&tier) else {
            permit.disarm();
            continue;
        };

        let Some((mut endpoint, used_affinity)) = providers.select_endpoint_with_affinity(
            &tier,
            req_caps.preferred_region.as_deref(),
            Some(cache_keys.affinity_hash),
            sticky_endpoint_url.as_deref(),
            tier_cfg.kv_cache_affinity,
            tier_cfg.kv_load_factor_threshold,
        ) else {
            permit.disarm();
            failed_hops.push((tier, "no_regional_endpoint".to_string()));
            continue;
        };
        if used_affinity {
            state.metrics.kv_affinity_hits_total.inc();
        }

        if endpoint.is_cooled_down() {
            permit.disarm();
            failed_hops.push((tier, "rate_limit_cooldown".to_string()));
            continue;
        }

        let Some(provider) = providers.get_provider(&endpoint.provider_name) else {
            permit.disarm();
            failed_hops.push((tier, "missing_provider".to_string()));
            continue;
        };

        let tier_sem_permit = if let Some(sem) = state.tier_limiters.get(&tier) {
            match Arc::clone(sem).try_acquire_owned() {
                Ok(p) => Some(p),
                Err(_) => {
                    permit.disarm();
                    failed_hops.push((tier, "tier_concurrency_full".to_string()));
                    continue;
                }
            }
        } else {
            None
        };

        let hop_ttft = Duration::from_millis(
            tier_cfg
                .ttft_timeout_ms
                .unwrap_or(policy.timeouts.ttft_timeout_ms),
        )
        .min(remaining_budget);

        // Build provider-adapted HTTP request using isolated provider pool + native prompt caching
        // + native streaming endpoints (LOOM-PROVIDER-002, LOOM-RUST-014, LOOM-CACHE-006, LOOM-V4-004)
        let target_url = if req.stream {
            ProviderStreamTranslator::streaming_url(provider.kind, &endpoint.url)
        } else {
            endpoint.url.clone()
        };
        let mut req_builder = match provider.kind {
            ProviderKind::Anthropic => {
                if inject_prompt_cache {
                    state.metrics.provider_prompt_cache_injected_total.inc();
                }
                let mut anth_payload = translate_request_to_anthropic_with_cache(
                    &req,
                    &tier_cfg.model_id,
                    inject_prompt_cache,
                );
                if req.stream {
                    anth_payload["stream"] = Value::Bool(true);
                }
                let mut rb = provider
                    .http
                    .post(&target_url)
                    .header("anthropic-version", "2023-06-01")
                    .header("x-request-id", &request_id)
                    .json(&anth_payload);
                if let Some(ref key) = provider.api_key {
                    rb = rb.header("x-api-key", key.expose());
                }
                rb
            }
            ProviderKind::Gemini => {
                if gemini_cached_handle.is_some() {
                    state.metrics.provider_prompt_cache_injected_total.inc();
                }
                let gem_payload =
                    translate_request_to_gemini_with_cache(&req, gemini_cached_handle.as_deref());
                let mut rb = provider
                    .http
                    .post(&target_url)
                    .header("x-request-id", &request_id)
                    .json(&gem_payload);
                if let Some(ref key) = provider.api_key {
                    rb = rb.header("x-goog-api-key", key.expose());
                }
                rb
            }
            ProviderKind::OpenAICompat => {
                let mut rb = provider
                    .http
                    .post(&target_url)
                    .header("x-request-id", &request_id);
                if inject_prompt_cache {
                    state.metrics.provider_prompt_cache_injected_total.inc();
                    let payload = build_openai_payload_with_prompt_cache_key(
                        &req,
                        &tier_cfg.model_id,
                        &cache_keys.prefix_key,
                    );
                    rb = rb.json(&payload);
                } else {
                    let upstream_view = req.as_upstream_view(&tier_cfg.model_id);
                    rb = rb.json(&upstream_view);
                }
                if let Some(ref key) = provider.api_key {
                    rb = rb.header("authorization", format!("Bearer {}", key.expose()));
                }
                rb
            }
            ProviderKind::AzureOpenAI => {
                let upstream_view = req.as_upstream_view(&tier_cfg.model_id);
                let mut rb = provider
                    .http
                    .post(&target_url)
                    .header("x-request-id", &request_id)
                    .json(&upstream_view);
                if let Some(ref key) = provider.api_key {
                    rb = rb.header("api-key", key.expose());
                }
                rb
            }
            ProviderKind::Bedrock => {
                let bedrock_payload = translate_request_to_bedrock_converse(&req);
                let body_bytes = serde_json::to_vec(&bedrock_payload).unwrap_or_default();
                let mut rb = provider
                    .http
                    .post(&target_url)
                    .header("content-type", "application/json")
                    .header("x-request-id", &request_id);
                if let (Some(ref ak), Some(ref sk)) =
                    (&provider.aws_access_key, &provider.aws_secret_key)
                {
                    let parsed = reqwest::Url::parse(&target_url).ok();
                    let host = parsed
                        .as_ref()
                        .and_then(|u| u.host_str())
                        .unwrap_or("bedrock-runtime.us-east-1.amazonaws.com");
                    let path_str = parsed.as_ref().map(|u| u.path()).unwrap_or("/");
                    let query_str = parsed.as_ref().and_then(|u| u.query()).unwrap_or("");
                    let region = provider.region.as_deref().unwrap_or("us-east-1");
                    let sig = sign_aws_sigv4(
                        "POST",
                        host,
                        path_str,
                        query_str,
                        &body_bytes,
                        region,
                        "bedrock",
                        ak.expose(),
                        sk.expose(),
                        provider.aws_session_token.as_ref().map(|t| t.expose()),
                        None,
                    );
                    rb = rb
                        .header("authorization", sig.authorization)
                        .header("x-amz-date", sig.x_amz_date)
                        .header("x-amz-content-sha256", sig.x_amz_content_sha256);
                    if let Some(st) = sig.x_amz_security_token {
                        rb = rb.header("x-amz-security-token", st);
                    }
                }
                rb.body(body_bytes)
            }
            ProviderKind::VertexAI => {
                if gemini_cached_handle.is_some() {
                    state.metrics.provider_prompt_cache_injected_total.inc();
                }
                let gem_payload =
                    translate_request_to_gemini_with_cache(&req, gemini_cached_handle.as_deref());
                let mut rb = provider
                    .http
                    .post(&target_url)
                    .header("x-request-id", &request_id)
                    .json(&gem_payload);
                if let Some(ref key) = provider.api_key {
                    rb = rb.header("authorization", format!("Bearer {}", key.expose()));
                }
                rb
            }
            ProviderKind::Mock => {
                let upstream_view = req.as_upstream_view(&tier_cfg.model_id);
                let mut rb = provider
                    .http
                    .post(&endpoint.url)
                    .header("x-loom-target-tier", &tier)
                    .header("x-request-id", &request_id)
                    .json(&upstream_view);
                if let Some(ref fs) = force_status_hdr {
                    rb = rb.header("x-mock-force-status", fs);
                }
                if let Some(ref ft) = force_tier_hdr {
                    rb = rb.header("x-mock-force-tier", ft);
                }
                rb
            }
        };

        for (hk, hv) in &provider.extra_headers {
            req_builder = req_builder.header(hk, hv);
        }

        // Optional speculative budget-bounded hedging on tail-latency-sensitive tiers (LOOM-REL-007)
        let hedge_candidate = tier_cfg
            .hedge_after_ms
            .filter(|&ms| ms > 0)
            .and_then(|delay_ms| {
                state.hedge_budget.record_eligible();
                let backup = providers.endpoints_for_tier(&tier).into_iter().find(|e| {
                    e.url != endpoint.url && !e.is_cooled_down() && !e.is_gpu_saturated()
                })?;
                let cloned_req = req_builder.try_clone()?;
                Some((Duration::from_millis(delay_ms), backup, cloned_req))
            });

        endpoint.inc_inflight();
        let up_start = Instant::now();
        let send_res = if let Some((hedge_delay, hedge_ep, hedge_rb)) = hedge_candidate {
            let primary_fut = req_builder.send();
            tokio::pin!(primary_fut);

            let stage1 = tokio::select! {
                _ = cancel_token.cancelled() => None,
                res = tokio::time::timeout(hedge_delay.min(hop_ttft), &mut primary_fut) => Some(res),
            };

            match stage1 {
                None => {
                    endpoint.dec_inflight();
                    drop(permit);
                    let avoided =
                        tier_cfg.compute_cost_usd(prompt_est, req.max_tokens.unwrap_or(128) as u64);
                    state.metrics.cancellation_avoided_usd_total.inc_by(avoided);
                    let status = StatusCode::from_u16(499).unwrap_or(StatusCode::REQUEST_TIMEOUT);
                    state
                        .metrics
                        .requests_total
                        .with_label_values(&[
                            "cancelled",
                            &decision.decision_source,
                            cache_status,
                            "499",
                        ])
                        .inc();
                    let mut resp = openai_error_response(
                        status,
                        "request cancelled while awaiting upstream",
                        "request_cancelled",
                        "request_cancelled",
                        &request_id,
                    );
                    attach_loom_headers(
                        resp.headers_mut(),
                        LoomHeaders {
                            cache_status,
                            tier: "cancelled",
                            decision_source: &decision.decision_source,
                            latency_ms: total_start.elapsed().as_secs_f64() * 1000.0,
                            cost_saved_usd: 0.0,
                            actual_cost_usd: 0.0,
                            decision_cost_usd: 0.0,
                            cost_status: "final",
                            request_id: &request_id,
                            budget_action: budget_action_hdr,
                        },
                    );
                    return resp;
                }
                Some(Ok(primary_done)) => Ok(primary_done),
                Some(Err(_elapsed)) => {
                    let rem_ttft = hop_ttft.saturating_sub(up_start.elapsed());
                    if !rem_ttft.is_zero()
                        && state.hedge_budget.try_acquire(tier_cfg.max_hedge_ratio)
                    {
                        if let (Ok(mut hreq), Ok(parsed_url)) =
                            (hedge_rb.build(), reqwest::Url::parse(&hedge_ep.url))
                        {
                            *hreq.url_mut() = parsed_url;
                            state.metrics.hedged_requests_total.inc();
                            hedge_ep.inc_inflight();
                            let hedge_fut = provider.http.execute(hreq);
                            let race = tokio::select! {
                                _ = cancel_token.cancelled() => None,
                                res = tokio::time::timeout(rem_ttft, async {
                                    tokio::select! {
                                        p = &mut primary_fut => (false, p),
                                        h = hedge_fut => (true, h),
                                    }
                                }) => Some(res),
                            };
                            hedge_ep.dec_inflight();
                            match race {
                                None => {
                                    endpoint.dec_inflight();
                                    drop(permit);
                                    let status = StatusCode::from_u16(499)
                                        .unwrap_or(StatusCode::REQUEST_TIMEOUT);
                                    return openai_error_response(
                                        status,
                                        "request cancelled during hedged race",
                                        "request_cancelled",
                                        "request_cancelled",
                                        &request_id,
                                    );
                                }
                                Some(Ok((hedge_won, winner_res))) => {
                                    if hedge_won {
                                        state.metrics.hedged_wins_total.inc();
                                        endpoint.dec_inflight();
                                        endpoint = hedge_ep;
                                        endpoint.inc_inflight();
                                    }
                                    Ok(winner_res)
                                }
                                Some(Err(timeout_err)) => Err(timeout_err),
                            }
                        } else {
                            tokio::time::timeout(rem_ttft, &mut primary_fut).await
                        }
                    } else {
                        tokio::time::timeout(rem_ttft, &mut primary_fut).await
                    }
                }
            }
        } else {
            tokio::select! {
                _ = cancel_token.cancelled() => {
                    endpoint.dec_inflight();
                    drop(permit);
                    let avoided = tier_cfg.compute_cost_usd(prompt_est, req.max_tokens.unwrap_or(128) as u64);
                    state.metrics.cancellation_avoided_usd_total.inc_by(avoided);
                    let status = StatusCode::from_u16(499).unwrap_or(StatusCode::REQUEST_TIMEOUT);
                    state
                        .metrics
                        .requests_total
                        .with_label_values(&["cancelled", &decision.decision_source, cache_status, "499"])
                        .inc();
                    let mut resp = openai_error_response(
                        status,
                        "request cancelled while awaiting upstream",
                        "request_cancelled",
                        "request_cancelled",
                        &request_id,
                    );
                    attach_loom_headers(
                        resp.headers_mut(),
                        LoomHeaders {
                            cache_status,
                            tier: "cancelled",
                            decision_source: &decision.decision_source,
                            latency_ms: total_start.elapsed().as_secs_f64() * 1000.0,
                            cost_saved_usd: 0.0,
                            actual_cost_usd: 0.0,
                            decision_cost_usd: 0.0,
                            cost_status: "final",
                            request_id: &request_id,
                            budget_action: budget_action_hdr,
                        },
                    );
                    return resp;
                }
                res = tokio::time::timeout(hop_ttft, req_builder.send()) => res,
            }
        };
        endpoint.dec_inflight();

        let upstream_resp = match send_res {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                tracing::warn!(%tier, error = %redact_secrets(&e.to_string()), "Upstream transport error; triggering failover");
                let st = permit.record_failure();
                state
                    .metrics
                    .circuit_breaker_state
                    .with_label_values(&[&tier])
                    .set(st.as_metric_value());
                failed_hops.push((tier, "transport_error".to_string()));
                continue;
            }
            Err(_) => {
                upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                state
                    .metrics
                    .upstream_timeouts_total
                    .with_label_values(&[&tier, "ttft"])
                    .inc();
                let st = permit.record_failure();
                state
                    .metrics
                    .circuit_breaker_state
                    .with_label_values(&[&tier])
                    .set(st.as_metric_value());
                failed_hops.push((tier, "ttft_timeout".to_string()));
                continue;
            }
        };

        endpoint.update_rate_limit_headers(upstream_resp.headers());
        let status = upstream_resp.status();
        let status_u16 = status.as_u16();
        let status_label = status_u16.to_string();

        if !status.is_success() {
            let resp_headers = upstream_resp.headers().clone();
            let content_type = resp_headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            let err_bytes = upstream_resp.bytes().await.unwrap_or_default();
            let err_text = String::from_utf8_lossy(&err_bytes);
            let canonical = CanonicalProviderError::classify(status_u16, &resp_headers, &err_text);

            if canonical.should_failover() {
                upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                match canonical {
                    CanonicalProviderError::RateLimited { retry_after_secs } => {
                        endpoint.set_cooldown(retry_after_secs);
                        let st = permit.record_failure();
                        state
                            .metrics
                            .circuit_breaker_state
                            .with_label_values(&[&tier])
                            .set(st.as_metric_value());
                        failed_hops.push((tier, format!("http_{status_u16}")));
                    }
                    CanonicalProviderError::Overloaded => {
                        endpoint.set_cooldown(5);
                        let st = permit.record_failure();
                        state
                            .metrics
                            .circuit_breaker_state
                            .with_label_values(&[&tier])
                            .set(st.as_metric_value());
                        failed_hops.push((tier, "overloaded_529".to_string()));
                    }
                    CanonicalProviderError::ContextLengthExceeded => {
                        // Escalate to larger-context tier without tripping breaker health
                        permit.disarm();
                        failed_hops.push((tier, "context_length_exceeded".to_string()));
                    }
                    _ => {
                        let st = permit.record_failure();
                        state
                            .metrics
                            .circuit_breaker_state
                            .with_label_values(&[&tier])
                            .set(st.as_metric_value());
                        failed_hops.push((tier, format!("http_{status_u16}")));
                    }
                }
                continue;
            }

            // Non-retriable 4xx (400, 401, 403, 404, 422): NEVER cache, NEVER record_success
            let st = permit.disarm();
            state
                .metrics
                .circuit_breaker_state
                .with_label_values(&[&tier])
                .set(st.as_metric_value());
            if matches!(canonical, CanonicalProviderError::AuthError) {
                state
                    .metrics
                    .provider_auth_errors_total
                    .with_label_values(&[&tier, &status_label])
                    .inc();
            }

            upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
            let overhead_ms =
                (total_start.elapsed().as_secs_f64() * 1000.0 - upstream_total_ms).max(0.001);
            state.metrics.proxy_overhead_ms.observe(overhead_ms);
            state
                .metrics
                .requests_total
                .with_label_values(&[&tier, &decision.decision_source, "BYPASS", &status_label])
                .inc();

            let mut resp = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(err_bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            attach_loom_headers(
                resp.headers_mut(),
                LoomHeaders {
                    cache_status: "BYPASS",
                    tier: &tier,
                    decision_source: &decision.decision_source,
                    latency_ms: overhead_ms,
                    cost_saved_usd: 0.0,
                    actual_cost_usd: 0.0,
                    decision_cost_usd: 0.0,
                    cost_status: "final",
                    request_id: &request_id,
                    budget_action: budget_action_hdr,
                },
            );
            return resp;
        }

        // Observe healthy TTFT into EWMA load balancer
        endpoint.observe_ttft_ms(up_start.elapsed().as_secs_f64() * 1000.0);

        if req.stream {
            let mut byte_stream = upstream_resp.bytes_stream();
            let mut translator = ProviderStreamTranslator::new(
                provider.kind,
                tier_cfg.model_id.clone(),
                format!("chatcmpl-{}", &request_id[..request_id.len().min(12)]),
            );
            let mut validator = SseStreamValidator::new(policy.cache.max_entry_bytes);
            let mut initial_chunks: Vec<Bytes> = Vec::new();
            let mut stream_eof_before_spawn = false;
            let mut early_fail_reason: Option<&'static str> = None;

            let peek_timeout = Duration::from_millis(
                tier_cfg
                    .ttft_timeout_ms
                    .unwrap_or(policy.timeouts.ttft_timeout_ms),
            )
            .min(total_deadline.saturating_duration_since(Instant::now()));

            while !validator.saw_valid_event() {
                let next_res = tokio::select! {
                    _ = cancel_token.cancelled() => {
                        drop(permit);
                        let st_code = StatusCode::from_u16(499).unwrap_or(StatusCode::REQUEST_TIMEOUT);
                        state
                            .metrics
                            .requests_total
                            .with_label_values(&["cancelled", &decision.decision_source, cache_status, "499"])
                            .inc();
                        let mut resp = openai_error_response(
                            st_code,
                            "request cancelled before first SSE chunk",
                            "request_cancelled",
                            "request_cancelled",
                            &request_id,
                        );
                        attach_loom_headers(
                            resp.headers_mut(),
                            LoomHeaders {
                                cache_status,
                                tier: "cancelled",
                                decision_source: &decision.decision_source,
                                latency_ms: total_start.elapsed().as_secs_f64() * 1000.0,
                                cost_saved_usd: 0.0,
                                actual_cost_usd: 0.0,
                                decision_cost_usd: 0.0,
                                cost_status: "final",
                                request_id: &request_id,
                                budget_action: budget_action_hdr,
                            },
                        );
                        return resp;
                    }
                    chunk = tokio::time::timeout(peek_timeout, byte_stream.next()) => chunk,
                };

                match next_res {
                    Ok(Some(Ok(raw_bytes))) => {
                        for bytes in translator.push_raw(&raw_bytes) {
                            validator.push_chunk(&bytes);
                            if validator.saw_error() {
                                early_fail_reason = Some("sse_early_error");
                                break;
                            }
                            initial_chunks.push(bytes);
                        }
                        if early_fail_reason.is_some() {
                            break;
                        }
                    }
                    Ok(Some(Err(_))) => {
                        early_fail_reason = Some("sse_early_transport_error");
                        break;
                    }
                    Ok(None) => {
                        for bytes in translator.finish() {
                            validator.push_chunk(&bytes);
                            initial_chunks.push(bytes);
                        }
                        validator.finish();
                        stream_eof_before_spawn = true;
                        if validator.saw_error() || !validator.saw_valid_event() {
                            early_fail_reason = Some("sse_empty_or_truncated");
                        }
                        break;
                    }
                    Err(_) => {
                        state
                            .metrics
                            .upstream_timeouts_total
                            .with_label_values(&[&tier, "ttft"])
                            .inc();
                        early_fail_reason = Some("sse_ttft_timeout");
                        break;
                    }
                }
            }

            if let Some(reason) = early_fail_reason {
                upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                retry_wasted_usd += tier_cfg.compute_cost_usd(prompt_est, 0);
                let st = permit.record_failure();
                state
                    .metrics
                    .circuit_breaker_state
                    .with_label_values(&[&tier])
                    .set(st.as_metric_value());
                failed_hops.push((tier, reason.to_string()));
                continue;
            }

            let st = permit.record_success();
            state
                .metrics
                .circuit_breaker_state
                .with_label_values(&[&tier])
                .set(st.as_metric_value());

            let stream_failover_hops = failed_hops.len();
            flush_failover_hops(&state.metrics, &mut failed_hops, &tier);

            let stream_ttft_ms = up_start.elapsed().as_secs_f64() * 1000.0;
            upstream_total_ms += stream_ttft_ms;
            let overhead_ms =
                (total_start.elapsed().as_secs_f64() * 1000.0 - upstream_total_ms).max(0.001);
            state.metrics.proxy_overhead_ms.observe(overhead_ms);
            state
                .metrics
                .requests_total
                .with_label_values(&[
                    &tier,
                    &decision.decision_source,
                    cache_status,
                    &status_label,
                ])
                .inc();

            let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(32);
            let cache_clone = state.cache.clone();
            let keys_clone = cache_keys.clone();
            let tier_clone = tier.clone();
            let model_clone = tier_cfg.model_id.clone();
            let provider_name_clone = endpoint.provider_name.clone();
            let endpoint_url_clone = endpoint.url.clone();
            let base_tier_ttl = policy
                .cache
                .tier_ttls
                .get(&tier)
                .copied()
                .unwrap_or(policy.cache.ttl_seconds);
            let effective_ttl = match cache_ctrl.max_age {
                Some(ma) => base_tier_ttl.min(ma.max(1)),
                None => base_tier_ttl,
            };
            let sf_leader_stream = sf_leader.take();
            let policy_clone = Arc::clone(&policy);
            let metrics_clone = Arc::clone(&state.metrics);
            let cb_clone = Arc::clone(&state.circuit_breakers);
            let budget_clone = Arc::clone(&state.budget_ledger);
            let billing_clone = state.billing_sink.clone();
            let egress_redact = state.egress_redaction_enabled;
            let req_id_clone = request_id.clone();
            let traceparent_clone = traceparent.clone();
            let tenant_id_clone = tenant.tenant_id.clone();
            let decision_src_clone = decision.decision_source.clone();
            let decision_conf = decision.confidence;
            let decision_esc_reason = decision.escalation_reason.clone();
            let cache_status_owned = cache_status.to_string();
            let token_for_stream = cancel_token.clone();
            let stream_idle_timeout = Duration::from_millis(policy.timeouts.stream_idle_timeout_ms);
            let client_write_timeout =
                Duration::from_millis(policy.timeouts.client_write_timeout_ms);
            let stream_span = tracing::Span::current();
            let router_for_feedback = state.router_client.clone();
            let feedback_prompt_stream = extract_feedback_prompt(&req);
            let stream_retried = stream_failover_hops > 0;
            let embedded_router_enabled = state.embedded_router;

            tokio::spawn(
                async move {
                    let _guard = cancel_guard;
                    let _inflight = inflight_guard;
                    let _tier_permit = tier_sem_permit;
                    let mut sf_leader_task = sf_leader_stream;
                    let mut completed_cleanly = true;
                    let mut stream_cancelled = false;
                    let mut egress_redactor = if egress_redact {
                        Some(StreamEgressRedactor::new())
                    } else {
                        None
                    };

                    for bytes in initial_chunks {
                        let out_bytes = if let Some(ref mut red) = egress_redactor {
                            let cleaned = red.push(&bytes);
                            if cleaned.is_empty() {
                                continue;
                            }
                            Bytes::from(cleaned)
                        } else {
                            bytes
                        };
                        match tokio::time::timeout(client_write_timeout, tx.send(Ok(out_bytes)))
                            .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => {
                                completed_cleanly = false;
                                break;
                            }
                            Err(_) => {
                                metrics_clone.slow_consumer_aborts_total.inc();
                                completed_cleanly = false;
                                break;
                            }
                        }
                    }

                    if completed_cleanly && !stream_eof_before_spawn {
                        loop {
                            let step_timeout = stream_idle_timeout
                                .min(total_deadline.saturating_duration_since(Instant::now()));
                            if step_timeout.is_zero() {
                                metrics_clone
                                    .upstream_timeouts_total
                                    .with_label_values(&[&tier_clone, "total_deadline"])
                                    .inc();
                                completed_cleanly = false;
                                break;
                            }

                            tokio::select! {
                                _ = token_for_stream.cancelled() => {
                                    completed_cleanly = false;
                                    stream_cancelled = true;
                                    break;
                                }
                                _ = tx.closed() => {
                                    completed_cleanly = false;
                                    stream_cancelled = true;
                                    break;
                                }
                                maybe_chunk = tokio::time::timeout(step_timeout, byte_stream.next()) => {
                                    match maybe_chunk {
                                        Ok(Some(Ok(raw_bytes))) => {
                                            let mut send_failed = false;
                                            for bytes in translator.push_raw(&raw_bytes) {
                                                validator.push_chunk(&bytes);
                                                if validator.saw_error() {
                                                    metrics_clone.stream_errors_total.inc();
                                                    let st = cb_clone.record_failure(&tier_clone);
                                                    metrics_clone
                                                        .circuit_breaker_state
                                                        .with_label_values(&[&tier_clone])
                                                        .set(st.as_metric_value());
                                                    completed_cleanly = false;
                                                }
                                                let out_bytes = if let Some(ref mut red) = egress_redactor {
                                                    let cleaned = red.push(&bytes);
                                                    if cleaned.is_empty() {
                                                        continue;
                                                    }
                                                    Bytes::from(cleaned)
                                                } else {
                                                    bytes
                                                };
                                                match tokio::time::timeout(client_write_timeout, tx.send(Ok(out_bytes))).await {
                                                    Ok(Ok(())) => {}
                                                    Ok(Err(_)) => {
                                                        completed_cleanly = false;
                                                        send_failed = true;
                                                        break;
                                                    }
                                                    Err(_) => {
                                                        metrics_clone.slow_consumer_aborts_total.inc();
                                                        completed_cleanly = false;
                                                        send_failed = true;
                                                        break;
                                                    }
                                                }
                                            }
                                            if send_failed {
                                                break;
                                            }
                                        }
                                        Ok(Some(Err(e))) => {
                                            metrics_clone.stream_errors_total.inc();
                                            let st = cb_clone.record_failure(&tier_clone);
                                            metrics_clone
                                                .circuit_breaker_state
                                                .with_label_values(&[&tier_clone])
                                                .set(st.as_metric_value());
                                            let err_evt = format!(
                                                "event: error\ndata: {}\n\n",
                                                json!({
                                                    "error": {
                                                        "message": format!("upstream stream interrupted: {e}"),
                                                        "type": "stream_error",
                                                        "param": null,
                                                        "code": "upstream_stream_error"
                                                    }
                                                })
                                            );
                                            let _ = tokio::time::timeout(
                                                Duration::from_millis(500),
                                                tx.send(Ok(Bytes::from(err_evt))),
                                            )
                                            .await;
                                            completed_cleanly = false;
                                            break;
                                        }
                                        Ok(None) => {
                                            for bytes in translator.finish() {
                                                validator.push_chunk(&bytes);
                                                let out_bytes = if let Some(ref mut red) = egress_redactor {
                                                    let cleaned = red.push(&bytes);
                                                    if cleaned.is_empty() {
                                                        continue;
                                                    }
                                                    Bytes::from(cleaned)
                                                } else {
                                                    bytes
                                                };
                                                let _ = tokio::time::timeout(
                                                    client_write_timeout,
                                                    tx.send(Ok(out_bytes)),
                                                )
                                                .await;
                                            }
                                            validator.finish();
                                            break;
                                        }
                                        Err(_) => {
                                            metrics_clone
                                                .upstream_timeouts_total
                                                .with_label_values(&[&tier_clone, "stream_idle"])
                                                .inc();
                                            metrics_clone.stream_errors_total.inc();
                                            let st = cb_clone.record_failure(&tier_clone);
                                            metrics_clone
                                                .circuit_breaker_state
                                                .with_label_values(&[&tier_clone])
                                                .set(st.as_metric_value());
                                            completed_cleanly = false;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(ref mut red) = egress_redactor {
                        let tail = red.finish();
                        if !tail.is_empty() && completed_cleanly {
                            let _ = tokio::time::timeout(
                                Duration::from_millis(500),
                                tx.send(Ok(Bytes::from(tail))),
                            )
                            .await;
                        }
                        if red.total_redactions > 0 {
                            metrics_clone
                                .egress_redactions_total
                                .inc_by(red.total_redactions as u64);
                        }
                    }

                    let (actual_prompt, actual_completion) = validator.usage_or_estimate(prompt_est);
                    if completed_cleanly
                        && (actual_completion > 0 || validator.is_complete_and_cacheable())
                    {
                        let usage = UsageBreakdown {
                            prompt_tokens: actual_prompt,
                            completion_tokens: actual_completion,
                            ..UsageBreakdown::default()
                        };
                        let ledger = CostLedgerEntry::compute(
                            policy_clone.tiers.get(&tier_clone),
                            policy_clone.tiers.get(&policy_clone.baseline_tier),
                            &usage,
                            false,
                            &decision_src_clone,
                            decision_ms,
                            retry_wasted_usd,
                        );
                        budget_clone.record_spend_usd(
                            &tenant_id_clone,
                            ledger.actual_upstream_usd
                                + ledger.retry_wasted_usd
                                + ledger.decision_plane_usd,
                        );
                        metrics_clone
                            .actual_spend_usd_total
                            .inc_by(ledger.actual_upstream_usd);
                        metrics_clone
                            .retry_wasted_usd_total
                            .inc_by(ledger.retry_wasted_usd);
                        metrics_clone
                            .decision_plane_cost_usd_total
                            .inc_by(ledger.decision_plane_usd);
                        metrics_clone
                            .net_cost_saved_usd_total
                            .inc_by(ledger.net_counterfactual_saved_usd);
                        metrics_clone
                            .cost_saved_usd_total
                            .inc_by(ledger.net_counterfactual_saved_usd);
                        billing_clone.emit(BillingEvent {
                            timestamp_unix_ms: BillingEvent::now_unix_ms(),
                            request_id: req_id_clone,
                            trace_id: Some(traceparent_clone),
                            tenant_id: tenant_id_clone,
                            tier: tier_clone.clone(),
                            model: model_clone,
                            provider: provider_name_clone,
                            decision_source: decision_src_clone,
                            decision_confidence: decision_conf,
                            escalation_reason: decision_esc_reason,
                            cache_status: cache_status_owned,
                            status_code: 200,
                            prompt_tokens: actual_prompt,
                            cached_read_tokens: 0,
                            cached_write_tokens: 0,
                            completion_tokens: actual_completion,
                            reasoning_tokens: 0,
                            actual_upstream_usd: ledger.actual_upstream_usd,
                            decision_plane_usd: ledger.decision_plane_usd,
                            retry_wasted_usd: ledger.retry_wasted_usd,
                            net_saved_usd: ledger.net_counterfactual_saved_usd,
                            latency_ms: overhead_ms,
                            failover_hops: stream_failover_hops,
                        });
                        if !embedded_router_enabled {
                            router_for_feedback.emit_feedback(FeedbackPayload {
                                prompt: feedback_prompt_stream.clone(),
                                chosen_tier: tier_clone.clone(),
                                true_tier: None,
                                reward: None,
                                cancelled: false,
                                retried: stream_retried,
                                observed_cost_usd: Some(
                                    ledger.actual_upstream_usd
                                        + ledger.retry_wasted_usd
                                        + ledger.decision_plane_usd,
                                ),
                                observed_ttft_ms: Some(stream_ttft_ms),
                            });
                        }
                    } else if stream_cancelled && !embedded_router_enabled {
                        router_for_feedback.emit_feedback(FeedbackPayload {
                            prompt: feedback_prompt_stream.clone(),
                            chosen_tier: tier_clone.clone(),
                            true_tier: None,
                            reward: None,
                            cancelled: true,
                            retried: stream_retried,
                            observed_cost_usd: None,
                            observed_ttft_ms: Some(stream_ttft_ms),
                        });
                    }

                    if completed_cleanly
                        && should_write_cache
                        && validator.is_complete_and_cacheable()
                    {
                        let frames: Vec<String> = if egress_redact {
                            validator
                                .into_frames()
                                .into_iter()
                                .map(|f| redact_egress_text(&f).0)
                                .collect()
                        } else {
                            validator.into_frames()
                        };
                        let payload = CachedPayload {
                            tier: tier_clone,
                            is_stream: true,
                            json_body: None,
                            sse_chunks: Some(frames),
                            prompt_tokens: actual_prompt,
                            completion_tokens: actual_completion,
                        };
                        if let Some(leader) = sf_leader_task.take() {
                            leader.publish_success(Arc::new(payload.clone()));
                        }
                        if let Err(e) = cache_clone
                            .put_full_and_prefix_with_options(
                                &keys_clone,
                                &payload,
                                Some(&endpoint_url_clone),
                                Some(effective_ttl),
                            )
                            .await
                        {
                            tracing::warn!(error = %e, "Redis SSE cache write failed");
                            metrics_clone.cache_errors_total.inc();
                        }
                    }
                }
                .instrument(stream_span),
            );

            let mut resp = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .header("x-accel-buffering", "no")
                .body(Body::from_stream(ReceiverStream::new(rx)))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());

            attach_loom_headers_with_privacy(
                resp.headers_mut(),
                LoomHeaders {
                    cache_status,
                    tier: &tier,
                    decision_source: &decision.decision_source,
                    latency_ms: overhead_ms,
                    cost_saved_usd: 0.0,
                    actual_cost_usd: 0.0,
                    decision_cost_usd: 0.0,
                    cost_status: "pending",
                    request_id: &request_id,
                    budget_action: budget_action_hdr,
                },
                hide_cache_headers,
                Some(&traceparent),
                Some(decision.confidence),
                decision.escalation_reason.as_deref(),
            );
            if tool_injection_flagged {
                resp.headers_mut().insert(
                    HeaderName::from_static("x-loom-tool-quarantine"),
                    HeaderValue::from_static("active"),
                );
            }
            return resp;
        } else {
            let body_budget = total_deadline.saturating_duration_since(Instant::now());
            let body_res = tokio::select! {
                _ = cancel_token.cancelled() => {
                    drop(permit);
                    let st_code = StatusCode::from_u16(499).unwrap_or(StatusCode::REQUEST_TIMEOUT);
                    state
                        .metrics
                        .requests_total
                        .with_label_values(&["cancelled", &decision.decision_source, cache_status, "499"])
                        .inc();
                    let mut resp = openai_error_response(
                        st_code,
                        "request cancelled while reading upstream body",
                        "request_cancelled",
                        "request_cancelled",
                        &request_id,
                    );
                    attach_loom_headers(
                        resp.headers_mut(),
                        LoomHeaders {
                            cache_status,
                            tier: "cancelled",
                            decision_source: &decision.decision_source,
                            latency_ms: total_start.elapsed().as_secs_f64() * 1000.0,
                            cost_saved_usd: 0.0,
                            actual_cost_usd: 0.0,
                            decision_cost_usd: 0.0,
                            cost_status: "final",
                            request_id: &request_id,
                            budget_action: budget_action_hdr,
                        },
                    );
                    return resp;
                }
                res = tokio::time::timeout(body_budget, upstream_resp.bytes()) => res,
            };

            let raw_resp_bytes = match body_res {
                Ok(Ok(b)) => b,
                Ok(Err(e)) => {
                    upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                    tracing::warn!(%tier, error = %e, "Failed reading upstream response body");
                    let st = permit.record_failure();
                    state
                        .metrics
                        .circuit_breaker_state
                        .with_label_values(&[&tier])
                        .set(st.as_metric_value());
                    if policy.retry.retry_on_body_read_error {
                        failed_hops.push((tier, "body_read_error".to_string()));
                        continue;
                    } else {
                        let overhead_ms = (total_start.elapsed().as_secs_f64() * 1000.0
                            - upstream_total_ms)
                            .max(0.001);
                        state
                            .metrics
                            .requests_total
                            .with_label_values(&[
                                &tier,
                                &decision.decision_source,
                                cache_status,
                                "502",
                            ])
                            .inc();
                        let mut resp = openai_error_response(
                            StatusCode::BAD_GATEWAY,
                            "Upstream response body interrupted after 200 OK (not retried to prevent duplicate billing).",
                            "upstream_body_error",
                            "body_read_error",
                            &request_id,
                        );
                        attach_loom_headers(
                            resp.headers_mut(),
                            LoomHeaders {
                                cache_status,
                                tier: &tier,
                                decision_source: &decision.decision_source,
                                latency_ms: overhead_ms,
                                cost_saved_usd: 0.0,
                                actual_cost_usd: 0.0,
                                decision_cost_usd: 0.0,
                                cost_status: "final",
                                request_id: &request_id,
                                budget_action: budget_action_hdr,
                            },
                        );
                        return resp;
                    }
                }
                Err(_) => {
                    upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                    state
                        .metrics
                        .upstream_timeouts_total
                        .with_label_values(&[&tier, "body_read"])
                        .inc();
                    let st = permit.record_failure();
                    state
                        .metrics
                        .circuit_breaker_state
                        .with_label_values(&[&tier])
                        .set(st.as_metric_value());
                    break;
                }
            };
            upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;

            // Translate Anthropic, Gemini/Vertex, or Bedrock native JSON responses into standard OpenAI JSON (LOOM-PROVIDER-002, LOOM-PROVIDER-009)
            let translated_bytes: Bytes = match provider.kind {
                ProviderKind::Anthropic => {
                    if let Ok(val) = serde_json::from_slice::<Value>(&raw_resp_bytes) {
                        let oai = translate_anthropic_response_to_openai(&val, &tier_cfg.model_id);
                        Bytes::from(serde_json::to_vec(&oai).unwrap_or_default())
                    } else {
                        raw_resp_bytes
                    }
                }
                ProviderKind::Gemini | ProviderKind::VertexAI => {
                    if let Ok(val) = serde_json::from_slice::<Value>(&raw_resp_bytes) {
                        let oai = translate_gemini_response_to_openai(&val, &tier_cfg.model_id);
                        Bytes::from(serde_json::to_vec(&oai).unwrap_or_default())
                    } else {
                        raw_resp_bytes
                    }
                }
                ProviderKind::Bedrock => {
                    if let Ok(val) = serde_json::from_slice::<Value>(&raw_resp_bytes) {
                        let oai = translate_bedrock_response_to_openai(&val, &tier_cfg.model_id);
                        Bytes::from(serde_json::to_vec(&oai).unwrap_or_default())
                    } else {
                        raw_resp_bytes
                    }
                }
                ProviderKind::Mock | ProviderKind::OpenAICompat | ProviderKind::AzureOpenAI => {
                    raw_resp_bytes
                }
            };

            // Optional egress PII/secret redaction BEFORE caching & returning (LOOM-SEC-011)
            let body_bytes: Bytes = if state.egress_redaction_enabled {
                if let Ok(body_str) = std::str::from_utf8(&translated_bytes) {
                    let (redacted, count) = crate::egress::redact_egress_text(body_str);
                    if count > 0 {
                        state.metrics.egress_redactions_total.inc_by(count as u64);
                        Bytes::from(redacted)
                    } else {
                        translated_bytes
                    }
                } else {
                    translated_bytes
                }
            } else {
                translated_bytes
            };

            let st = permit.record_success();
            state
                .metrics
                .circuit_breaker_state
                .with_label_values(&[&tier])
                .set(st.as_metric_value());

            // Production Speculative Small-Model Cascade Verifier (LOOM-V4-014):
            // Accept verified cheap drafts immediately; otherwise record exact draft spend in
            // `retry_wasted_usd` and transparently escalate to the next candidate tier.
            if speculative_draft_active && tier == policy.speculative_cascade.draft_tier {
                let parsed_draft =
                    serde_json::from_slice::<Value>(&body_bytes).unwrap_or(Value::Null);
                let (verified, _reason) = crate::fast_router::verify_speculative_draft(
                    &req,
                    &parsed_draft,
                    policy.speculative_cascade.min_draft_chars,
                );
                speculative_draft_active = false;
                if verified {
                    state.metrics.speculative_draft_accepted_total.inc();
                    speculative_status_hdr = Some("DRAFT_ACCEPTED");
                } else {
                    let draft_usage = UsageBreakdown::from_openai_json(&body_bytes, prompt_est);
                    retry_wasted_usd += tier_cfg.compute_detailed_cost_usd(&draft_usage);
                    state.metrics.speculative_escalated_total.inc();
                    speculative_status_hdr = Some("ESCALATED");
                    speculative_escalation_hop = true;
                    continue;
                }
            }

            let failover_hops_count = failed_hops.len();
            flush_failover_hops(&state.metrics, &mut failed_hops, &tier);

            // 5-component CostLedger & per-tenant budget attribution (LOOM-COST-002, LOOM-COST-003)
            let usage = UsageBreakdown::from_openai_json(&body_bytes, prompt_est);
            let ledger = CostLedgerEntry::compute(
                Some(tier_cfg),
                policy.tiers.get(&policy.baseline_tier),
                &usage,
                false,
                &decision.decision_source,
                decision_ms,
                retry_wasted_usd,
            );
            state.budget_ledger.record_spend_usd(
                &tenant.tenant_id,
                ledger.actual_upstream_usd + ledger.retry_wasted_usd + ledger.decision_plane_usd,
            );
            state
                .metrics
                .actual_spend_usd_total
                .inc_by(ledger.actual_upstream_usd);
            state
                .metrics
                .retry_wasted_usd_total
                .inc_by(ledger.retry_wasted_usd);
            state
                .metrics
                .decision_plane_cost_usd_total
                .inc_by(ledger.decision_plane_usd);
            state
                .metrics
                .net_cost_saved_usd_total
                .inc_by(ledger.net_counterfactual_saved_usd);
            state
                .metrics
                .cost_saved_usd_total
                .inc_by(ledger.net_counterfactual_saved_usd);

            if should_write_cache && body_bytes.len() <= policy.cache.max_entry_bytes {
                if let Ok(body_str) = std::str::from_utf8(&body_bytes) {
                    let payload = CachedPayload {
                        tier: tier.clone(),
                        is_stream: false,
                        json_body: Some(body_str.to_string()),
                        sse_chunks: None,
                        prompt_tokens: usage.prompt_tokens,
                        completion_tokens: usage.completion_tokens,
                    };
                    if let Some(leader) = sf_leader.take() {
                        leader.publish_success(Arc::new(payload.clone()));
                    }
                    let base_tier_ttl = policy
                        .cache
                        .tier_ttls
                        .get(&tier)
                        .copied()
                        .unwrap_or(policy.cache.ttl_seconds);
                    let effective_ttl = match cache_ctrl.max_age {
                        Some(ma) => base_tier_ttl.min(ma.max(1)),
                        None => base_tier_ttl,
                    };
                    if let Err(e) = state
                        .cache
                        .put_full_and_prefix_with_options(
                            &cache_keys,
                            &payload,
                            Some(&endpoint.url),
                            Some(effective_ttl),
                        )
                        .await
                    {
                        tracing::warn!(error = %e, "Redis cache write failed");
                        state.metrics.cache_errors_total.inc();
                    }
                }
            }

            let overhead_ms =
                (total_start.elapsed().as_secs_f64() * 1000.0 - upstream_total_ms).max(0.001);
            state.metrics.proxy_overhead_ms.observe(overhead_ms);
            state
                .metrics
                .requests_total
                .with_label_values(&[
                    &tier,
                    &decision.decision_source,
                    cache_status,
                    &status_label,
                ])
                .inc();

            state.billing_sink.emit(BillingEvent {
                timestamp_unix_ms: BillingEvent::now_unix_ms(),
                request_id: request_id.clone(),
                trace_id: Some(traceparent.clone()),
                tenant_id: tenant.tenant_id.clone(),
                tier: tier.clone(),
                model: tier_cfg.model_id.clone(),
                provider: endpoint.provider_name.clone(),
                decision_source: decision.decision_source.clone(),
                decision_confidence: decision.confidence,
                escalation_reason: decision.escalation_reason.clone(),
                cache_status: cache_status.to_string(),
                status_code: status.as_u16(),
                prompt_tokens: usage.prompt_tokens,
                cached_read_tokens: usage.cached_read_tokens,
                cached_write_tokens: usage.cached_write_tokens,
                completion_tokens: usage.completion_tokens,
                reasoning_tokens: usage.reasoning_tokens,
                actual_upstream_usd: ledger.actual_upstream_usd,
                decision_plane_usd: ledger.decision_plane_usd,
                retry_wasted_usd: ledger.retry_wasted_usd,
                net_saved_usd: ledger.net_counterfactual_saved_usd,
                latency_ms: total_start.elapsed().as_secs_f64() * 1000.0,
                failover_hops: failover_hops_count,
            });
            state
                .metrics
                .record_tenant_request(&tenant.tenant_id, &tier);
            if state.otel.is_enabled() {
                let end_ns = crate::otel::GenAiSpan::now_unix_nanos();
                let dur_ns = (total_start.elapsed().as_nanos() as u64).min(end_ns);
                state.otel.record(crate::otel::GenAiSpan {
                    traceparent: traceparent.clone(),
                    name: "loom.chat.completions".to_string(),
                    start_unix_nanos: end_ns - dur_ns,
                    end_unix_nanos: end_ns,
                    provider: endpoint.provider_name.clone(),
                    model: tier_cfg.model_id.clone(),
                    tier: tier.clone(),
                    decision_source: decision.decision_source.clone(),
                    cache_status: cache_status.to_string(),
                    tenant_id: tenant.tenant_id.clone(),
                    status_code: status.as_u16(),
                    prompt_tokens: usage.prompt_tokens,
                    completion_tokens: usage.completion_tokens,
                    actual_cost_usd: ledger.actual_upstream_usd,
                    net_saved_usd: ledger.net_counterfactual_saved_usd,
                });
            }
            if !state.embedded_router && status.is_success() {
                state.router_client.emit_feedback(FeedbackPayload {
                    prompt: extract_feedback_prompt(&req),
                    chosen_tier: tier.clone(),
                    true_tier: None,
                    reward: None,
                    cancelled: false,
                    retried: failover_hops_count > 0,
                    observed_cost_usd: Some(
                        ledger.actual_upstream_usd
                            + ledger.retry_wasted_usd
                            + ledger.decision_plane_usd,
                    ),
                    observed_ttft_ms: Some(upstream_total_ms),
                });
            }

            let mut resp = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body_bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());

            attach_loom_headers_with_privacy(
                resp.headers_mut(),
                LoomHeaders {
                    cache_status,
                    tier: &tier,
                    decision_source: &decision.decision_source,
                    latency_ms: overhead_ms,
                    cost_saved_usd: ledger.net_counterfactual_saved_usd,
                    actual_cost_usd: ledger.actual_upstream_usd,
                    decision_cost_usd: ledger.decision_plane_usd,
                    cost_status: "final",
                    request_id: &request_id,
                    budget_action: budget_action_hdr,
                },
                hide_cache_headers,
                Some(&traceparent),
                Some(decision.confidence),
                decision.escalation_reason.as_deref(),
            );
            if let Some(spec_val) = speculative_status_hdr {
                resp.headers_mut().insert(
                    HeaderName::from_static("x-loom-speculative"),
                    HeaderValue::from_static(spec_val),
                );
            }
            if ledger.retry_wasted_usd > 0.0 {
                if let Ok(v) = HeaderValue::from_str(&format!("{:.6}", ledger.retry_wasted_usd)) {
                    resp.headers_mut()
                        .insert(HeaderName::from_static("x-loom-retry-wasted-usd"), v);
                }
            }
            if tool_injection_flagged {
                resp.headers_mut().insert(
                    HeaderName::from_static("x-loom-tool-quarantine"),
                    HeaderValue::from_static("active"),
                );
            }
            if rl_decision.limit_rpm > 0 {
                if let Ok(v) = HeaderValue::from_str(&rl_decision.limit_rpm.to_string()) {
                    resp.headers_mut()
                        .insert(HeaderName::from_static("x-ratelimit-limit-requests"), v);
                }
                if let Ok(v) = HeaderValue::from_str(&rl_decision.remaining_rpm.to_string()) {
                    resp.headers_mut()
                        .insert(HeaderName::from_static("x-ratelimit-remaining-requests"), v);
                }
            }
            return resp;
        }
    }

    flush_failover_hops(&state.metrics, &mut failed_hops, "exhausted");
    let overhead_ms = (total_start.elapsed().as_secs_f64() * 1000.0 - upstream_total_ms).max(0.001);
    state.metrics.proxy_overhead_ms.observe(overhead_ms);
    state
        .metrics
        .requests_total
        .with_label_values(&[
            &decision.tier,
            &decision.decision_source,
            cache_status,
            "502",
        ])
        .inc();

    let mut resp = openai_error_response(
        StatusCode::BAD_GATEWAY,
        "All upstream inference tiers failed, timed out, or have open circuits.",
        "upstream_unavailable",
        "upstream_unavailable",
        &request_id,
    );
    attach_loom_headers(
        resp.headers_mut(),
        LoomHeaders {
            cache_status,
            tier: &decision.tier,
            decision_source: &decision.decision_source,
            latency_ms: overhead_ms,
            cost_saved_usd: 0.0,
            actual_cost_usd: 0.0,
            decision_cost_usd: 0.0,
            cost_status: "final",
            request_id: &request_id,
            budget_action: budget_action_hdr,
        },
    );
    resp
}
