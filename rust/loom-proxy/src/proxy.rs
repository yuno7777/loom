use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::cache::PrefixCache;
use crate::cancel::CancellationRegistry;
use crate::circuit_breaker::CircuitBreakerRegistry;
use crate::config::{ProxyConfig, RoutingPolicy};
use crate::metrics::LoomMetrics;
use crate::router_client::RouterClient;
use crate::types::{CachedPayload, ChatCompletionRequest};

pub struct ProxyState {
    pub policy: RoutingPolicy,
    pub cache: PrefixCache,
    pub router_client: RouterClient,
    pub circuit_breakers: CircuitBreakerRegistry,
    pub cancel_registry: Arc<CancellationRegistry>,
    pub metrics: Arc<LoomMetrics>,
    pub http: reqwest::Client,
    pub allow_test_hooks: bool,
}

impl ProxyState {
    pub async fn from_config(cfg: ProxyConfig) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .pool_max_idle_per_host(256)
            .tcp_nodelay(true)
            .build()
            .expect("failed to build reqwest client");

        let cache = PrefixCache::connect_redis(
            cfg.redis_url.as_deref(),
            cfg.policy.cache.enabled,
            cfg.policy.cache.ttl_seconds,
            cfg.policy.cache.prefix_window_messages,
        )
        .await;

        let router_client = RouterClient::new(
            http.clone(),
            &cfg.brain_url,
            cfg.policy.cascade.brain_timeout_ms,
            cfg.policy.cascade.safe_default_tier.clone(),
        );

        let tier_names: Vec<String> = cfg.policy.tiers.keys().cloned().collect();
        let circuit_breakers =
            CircuitBreakerRegistry::new(cfg.policy.circuit_breaker.clone(), tier_names.clone());
        let metrics = Arc::new(LoomMetrics::new());
        for t in &tier_names {
            metrics
                .circuit_breaker_state
                .with_label_values(&[t.as_str()])
                .set(0.0);
        }

        Arc::new(Self {
            policy: cfg.policy,
            cache,
            router_client,
            circuit_breakers,
            cancel_registry: Arc::new(CancellationRegistry::new()),
            metrics,
            http,
            allow_test_hooks: cfg.allow_test_hooks,
        })
    }

    pub fn new_for_test(policy: RoutingPolicy, cache: PrefixCache, brain_url: &str) -> Arc<Self> {
        Self::new_for_test_with_hooks(policy, cache, brain_url, false)
    }

    pub fn new_for_test_with_hooks(
        policy: RoutingPolicy,
        cache: PrefixCache,
        brain_url: &str,
        allow_test_hooks: bool,
    ) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .tcp_nodelay(true)
            .build()
            .expect("test reqwest client");
        let router_client = RouterClient::new(
            http.clone(),
            brain_url,
            policy.cascade.brain_timeout_ms,
            policy.cascade.safe_default_tier.clone(),
        );
        let tier_names: Vec<String> = policy.tiers.keys().cloned().collect();
        let circuit_breakers =
            CircuitBreakerRegistry::new(policy.circuit_breaker.clone(), tier_names.clone());
        let metrics = Arc::new(LoomMetrics::new());
        for t in &tier_names {
            metrics
                .circuit_breaker_state
                .with_label_values(&[t.as_str()])
                .set(0.0);
        }
        Arc::new(Self {
            policy,
            cache,
            router_client,
            circuit_breakers,
            cancel_registry: Arc::new(CancellationRegistry::new()),
            metrics,
            http,
            allow_test_hooks,
        })
    }
}

struct InflightGuard {
    metrics: Arc<LoomMetrics>,
}

impl InflightGuard {
    fn new(metrics: Arc<LoomMetrics>) -> Self {
        metrics.inflight_requests.inc();
        Self { metrics }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.metrics.inflight_requests.dec();
    }
}

fn attach_loom_headers(
    headers: &mut HeaderMap,
    cache_status: &str,
    tier: &str,
    decision_source: &str,
    latency_ms: f64,
    cost_saved_usd: f64,
) {
    let pairs = [
        ("x-loom-cache", cache_status.to_string()),
        ("x-loom-tier", tier.to_string()),
        ("x-loom-decision-source", decision_source.to_string()),
        ("x-loom-latency-ms", format!("{latency_ms:.3}")),
        ("x-loom-cost-saved-usd", format!("{cost_saved_usd:.6}")),
    ];
    for (k, v) in pairs {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            headers.insert(name, val);
        }
    }
}

fn is_truthy_header(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
        .unwrap_or(false)
}

fn extract_usage_tokens(body: &[u8], fallback_prompt: u64) -> (u64, u64) {
    if let Ok(val) = serde_json::from_slice::<Value>(body) {
        if let Some(usage) = val.get("usage") {
            let p = usage
                .get("prompt_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(fallback_prompt);
            let c = usage
                .get("completion_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(16);
            return (p, c);
        }
    }
    (fallback_prompt, 16)
}

fn build_candidate_chain(policy: &RoutingPolicy, primary: &str) -> Vec<String> {
    let mut chain = Vec::with_capacity(4);
    if policy.tiers.contains_key(primary) {
        chain.push(primary.to_string());
    } else if policy.tiers.contains_key(&policy.cascade.safe_default_tier) {
        chain.push(policy.cascade.safe_default_tier.clone());
    }
    if let Some(cfg) = policy.tiers.get(primary) {
        for next in &cfg.failover_chain {
            if policy.tiers.contains_key(next) && !chain.contains(next) {
                chain.push(next.clone());
            }
        }
    }
    chain
}

pub async fn healthz(State(state): State<Arc<ProxyState>>) -> impl IntoResponse {
    let redis_ok = state.cache.ping().await;
    let breakers = state.circuit_breakers.snapshot();
    Json(json!({
        "status": "ok",
        "redis_connected": redis_ok,
        "circuit_breakers": breakers,
    }))
}

pub async fn metrics_handler(State(state): State<Arc<ProxyState>>) -> impl IntoResponse {
    let body = state.metrics.render_prometheus();
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
}

pub async fn chat_completions(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<ChatCompletionRequest>,
) -> Response {
    let total_start = Instant::now();
    let _inflight = InflightGuard::new(Arc::clone(&state.metrics));

    let request_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let session_id = headers
        .get("x-loom-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let (cancel_guard, cancelled_prior) = state
        .cancel_registry
        .register(session_id, request_id.clone());
    if cancelled_prior {
        state.metrics.stale_requests_cancelled_total.inc();
    }
    let cancel_token = cancel_guard.token();

    let bypass_hdr_name = state.policy.cache.bypass_header.to_ascii_lowercase();
    let cache_bypass = is_truthy_header(&headers, &bypass_hdr_name);
    let force_low_confidence =
        state.allow_test_hooks && is_truthy_header(&headers, "x-loom-test-force-low-confidence");
    let cache_keys = state.cache.keys(&req.model, req.stream, &req.messages);

    // 1. Prefix-aware Redis cache lookup
    let cache_status: &'static str = if cache_bypass || !state.policy.cache.enabled {
        "BYPASS"
    } else {
        match state.cache.get_full(&cache_keys.full_key).await {
            Ok(Some(cached)) => {
                state.metrics.cache_hits_total.inc();
                let cost_saved = state.policy.compute_cost_saved_usd(
                    &cached.tier,
                    true,
                    cached.prompt_tokens,
                    cached.completion_tokens,
                );
                state.metrics.cost_saved_usd_total.inc_by(cost_saved);
                let overhead_ms = total_start.elapsed().as_secs_f64() * 1000.0;
                state.metrics.proxy_overhead_ms.observe(overhead_ms);
                state
                    .metrics
                    .requests_total
                    .with_label_values(&[&cached.tier, "cache", "HIT", "200"])
                    .inc();

                let mut resp = if cached.is_stream {
                    let chunks = cached.sse_chunks.unwrap_or_default();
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
                    let body = cached.json_body.unwrap_or_else(|| "{}".to_string());
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                };

                attach_loom_headers(
                    resp.headers_mut(),
                    "HIT",
                    &cached.tier,
                    "cache",
                    overhead_ms,
                    cost_saved,
                );
                return resp;
            }
            Ok(None) => {
                state.metrics.cache_misses_total.inc();
                if let Ok(true) = state.cache.check_prefix_hit(&cache_keys.prefix_key).await {
                    state.metrics.prefix_cache_hits_total.inc();
                }
                "MISS"
            }
            Err(e) => {
                tracing::warn!(error = %e, "Redis cache read failed; failing open");
                state.metrics.cache_errors_total.inc();
                "MISS"
            }
        }
    };

    // 2. Control Plane 3-tier decision cascade
    let decision = match state
        .router_client
        .decide(&req, &request_id, force_low_confidence, &cancel_token)
        .await
    {
        Ok(d) => d,
        Err(_) => {
            let status = StatusCode::from_u16(499).unwrap_or(StatusCode::REQUEST_TIMEOUT);
            let mut resp = (
                status,
                Json(json!({
                    "error": {
                        "message": "request cancelled by newer session request",
                        "type": "request_cancelled"
                    }
                })),
            )
                .into_response();
            attach_loom_headers(
                resp.headers_mut(),
                cache_status,
                "cancelled",
                "safe_default",
                total_start.elapsed().as_secs_f64() * 1000.0,
                0.0,
            );
            return resp;
        }
    };

    if decision.blocked && state.policy.cascade.block_on_prompt_injection {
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
                    "injection_probability": decision.injection_probability
                }
            })),
        )
            .into_response();
        attach_loom_headers(
            resp.headers_mut(),
            cache_status,
            "blocked",
            &decision.decision_source,
            overhead_ms,
            0.0,
        );
        return resp;
    }

    // 3. Upstream forwarding with per-tier circuit breaker + automatic failover
    let candidates = build_candidate_chain(&state.policy, &decision.tier);
    let mut last_failed: Option<(String, String)> = None;
    let mut upstream_total_ms = 0.0_f64;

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

    for tier in candidates {
        let (allowed, cb_state) = state.circuit_breakers.allow_request(&tier);
        state
            .metrics
            .circuit_breaker_state
            .with_label_values(&[&tier])
            .set(cb_state.as_metric_value());

        if !allowed {
            last_failed = Some((tier, "circuit_open".to_string()));
            continue;
        }

        let Some(tier_cfg) = state.policy.tiers.get(&tier) else {
            continue;
        };

        let mut upstream_req = req.clone();
        upstream_req.model = tier_cfg.model_id.clone();

        let mut req_builder = state
            .http
            .post(&tier_cfg.upstream_url)
            .header("x-loom-target-tier", &tier)
            .header("x-request-id", &request_id)
            .json(&upstream_req);

        if let Some(ref fs) = force_status_hdr {
            req_builder = req_builder.header("x-mock-force-status", fs);
        }
        if let Some(ref ft) = force_tier_hdr {
            req_builder = req_builder.header("x-mock-force-tier", ft);
        }

        let up_start = Instant::now();
        let send_res = tokio::select! {
            _ = cancel_token.cancelled() => {
                let status = StatusCode::from_u16(499).unwrap_or(StatusCode::REQUEST_TIMEOUT);
                let mut resp = (
                    status,
                    Json(json!({
                        "error": {
                            "message": "request cancelled while awaiting upstream",
                            "type": "request_cancelled"
                        }
                    })),
                ).into_response();
                attach_loom_headers(
                    resp.headers_mut(),
                    cache_status,
                    &tier,
                    &decision.decision_source,
                    total_start.elapsed().as_secs_f64() * 1000.0,
                    0.0,
                );
                return resp;
            }
            res = req_builder.send() => res,
        };

        let upstream_resp = match send_res {
            Ok(r) => r,
            Err(e) => {
                upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                tracing::warn!(%tier, error = %e, "Upstream transport error; triggering failover");
                let st = state.circuit_breakers.record_failure(&tier);
                state
                    .metrics
                    .circuit_breaker_state
                    .with_label_values(&[&tier])
                    .set(st.as_metric_value());
                last_failed = Some((tier, "transport_error".to_string()));
                continue;
            }
        };

        let status = upstream_resp.status();
        if matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504) {
            upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
            let st = state.circuit_breakers.record_failure(&tier);
            state
                .metrics
                .circuit_breaker_state
                .with_label_values(&[&tier])
                .set(st.as_metric_value());
            last_failed = Some((tier, format!("http_{}", status.as_u16())));
            continue;
        }

        // Upstream succeeded!
        let st = state.circuit_breakers.record_success(&tier);
        state
            .metrics
            .circuit_breaker_state
            .with_label_values(&[&tier])
            .set(st.as_metric_value());

        if let Some((from_tier, reason)) = last_failed.take() {
            state
                .metrics
                .failover_total
                .with_label_values(&[&from_tier, &tier, &reason])
                .inc();
        }

        let prompt_est = req.estimate_prompt_tokens();

        if req.stream {
            upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
            let overhead_ms =
                (total_start.elapsed().as_secs_f64() * 1000.0 - upstream_total_ms).max(0.001);
            let completion_est = req.max_tokens.unwrap_or(24) as u64;
            let cost_saved =
                state
                    .policy
                    .compute_cost_saved_usd(&tier, false, prompt_est, completion_est);

            state.metrics.proxy_overhead_ms.observe(overhead_ms);
            state.metrics.cost_saved_usd_total.inc_by(cost_saved);
            state
                .metrics
                .requests_total
                .with_label_values(&[&tier, &decision.decision_source, cache_status, "200"])
                .inc();

            let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(32);
            let mut byte_stream = upstream_resp.bytes_stream();
            let cache_clone = state.cache.clone();
            let keys_clone = cache_keys.clone();
            let tier_clone = tier.clone();
            let should_cache = !cache_bypass && state.policy.cache.enabled;
            let token_for_stream = cancel_token.clone();

            tokio::spawn(async move {
                // Keep cancel_guard alive for the lifetime of the stream so drop cancels upstream
                let _guard = cancel_guard;
                let mut collected: Vec<String> = Vec::new();
                let mut completed_cleanly = true;

                loop {
                    tokio::select! {
                        _ = token_for_stream.cancelled() => {
                            completed_cleanly = false;
                            break;
                        }
                        maybe_chunk = byte_stream.next() => {
                            match maybe_chunk {
                                Some(Ok(bytes)) => {
                                    if should_cache {
                                        if let Ok(s) = std::str::from_utf8(&bytes) {
                                            collected.push(s.to_string());
                                        }
                                    }
                                    if tx.send(Ok(bytes)).await.is_err() {
                                        completed_cleanly = false;
                                        break;
                                    }
                                }
                                Some(Err(e)) => {
                                    let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                                    completed_cleanly = false;
                                    break;
                                }
                                None => break,
                            }
                        }
                    }
                }

                if completed_cleanly && should_cache && !collected.is_empty() {
                    let payload = CachedPayload {
                        tier: tier_clone,
                        is_stream: true,
                        json_body: None,
                        sse_chunks: Some(collected),
                        prompt_tokens: prompt_est,
                        completion_tokens: completion_est,
                    };
                    let _ = cache_clone.put_full_and_prefix(&keys_clone, &payload).await;
                }
            });

            let mut resp = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .header("x-accel-buffering", "no")
                .body(Body::from_stream(ReceiverStream::new(rx)))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());

            attach_loom_headers(
                resp.headers_mut(),
                cache_status,
                &tier,
                &decision.decision_source,
                overhead_ms,
                cost_saved,
            );
            return resp;
        } else {
            let body_bytes = match upstream_resp.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                    tracing::warn!(%tier, error = %e, "Failed reading upstream response body");
                    let st = state.circuit_breakers.record_failure(&tier);
                    state
                        .metrics
                        .circuit_breaker_state
                        .with_label_values(&[&tier])
                        .set(st.as_metric_value());
                    last_failed = Some((tier, "body_read_error".to_string()));
                    continue;
                }
            };
            upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;

            let (prompt_tokens, completion_tokens) = extract_usage_tokens(&body_bytes, prompt_est);
            let cost_saved =
                state
                    .policy
                    .compute_cost_saved_usd(&tier, false, prompt_tokens, completion_tokens);

            if !cache_bypass && state.policy.cache.enabled {
                if let Ok(body_str) = std::str::from_utf8(&body_bytes) {
                    let payload = CachedPayload {
                        tier: tier.clone(),
                        is_stream: false,
                        json_body: Some(body_str.to_string()),
                        sse_chunks: None,
                        prompt_tokens,
                        completion_tokens,
                    };
                    if let Err(e) = state.cache.put_full_and_prefix(&cache_keys, &payload).await {
                        tracing::warn!(error = %e, "Redis cache write failed");
                        state.metrics.cache_errors_total.inc();
                    }
                }
            }

            let overhead_ms =
                (total_start.elapsed().as_secs_f64() * 1000.0 - upstream_total_ms).max(0.001);
            state.metrics.proxy_overhead_ms.observe(overhead_ms);
            state.metrics.cost_saved_usd_total.inc_by(cost_saved);
            state
                .metrics
                .requests_total
                .with_label_values(&[&tier, &decision.decision_source, cache_status, "200"])
                .inc();

            let mut resp = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body_bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());

            attach_loom_headers(
                resp.headers_mut(),
                cache_status,
                &tier,
                &decision.decision_source,
                overhead_ms,
                cost_saved,
            );
            return resp;
        }
    }

    // All candidate tiers exhausted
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

    let mut resp = (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": {
                "message": "All upstream inference tiers failed or have open circuits.",
                "type": "upstream_unavailable"
            }
        })),
    )
        .into_response();
    attach_loom_headers(
        resp.headers_mut(),
        cache_status,
        &decision.tier,
        &decision.decision_source,
        overhead_ms,
        0.0,
    );
    resp
}
