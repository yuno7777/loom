use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio_stream::wrappers::ReceiverStream;
use tracing::Instrument;
use uuid::Uuid;

use crate::auth::{default_cors_origins, AuthConfig, KeyRole};
use crate::cache::PrefixCache;
use crate::cancel::CancellationRegistry;
use crate::circuit_breaker::{CircuitBreakerRegistry, RetryBudget};
use crate::config::{DegradedSecurityMode, ProxyConfig, RoutingPolicy};
use crate::edge_guard::screen_messages;
use crate::metrics::LoomMetrics;
use crate::router_client::RouterClient;
use crate::sse::SseStreamValidator;
use crate::types::{CachedPayload, ChatCompletionRequest};

/// Tracks in-flight HTTP handlers and spawned SSE tasks for graceful shutdown draining (LOOM-RUST-007).
#[derive(Default)]
pub struct ActiveTaskTracker {
    count: AtomicUsize,
    zero_notify: Notify,
}

impl ActiveTaskTracker {
    pub fn track(self: &Arc<Self>) -> ActiveTaskGuard {
        self.count.fetch_add(1, Ordering::AcqRel);
        ActiveTaskGuard {
            tracker: Arc::clone(self),
        }
    }

    pub fn active(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    pub async fn wait_zero(&self, grace: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + grace;
        while self.count.load(Ordering::Acquire) > 0 {
            let notified = self.zero_notify.notified();
            if self.count.load(Ordering::Acquire) == 0 {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.count.load(Ordering::Acquire) == 0;
            }
        }
        true
    }
}

pub struct ActiveTaskGuard {
    tracker: Arc<ActiveTaskTracker>,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        if self.tracker.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.tracker.zero_notify.notify_waiters();
        }
    }
}

pub struct ProxyState {
    pub policy: RoutingPolicy,
    pub cache: PrefixCache,
    pub router_client: RouterClient,
    pub circuit_breakers: Arc<CircuitBreakerRegistry>,
    pub retry_budget: Arc<RetryBudget>,
    pub cancel_registry: Arc<CancellationRegistry>,
    pub metrics: Arc<LoomMetrics>,
    pub http: reqwest::Client,
    pub allow_test_hooks: bool,
    pub auth: AuthConfig,
    pub cors_allowed_origins: Vec<String>,
    pub max_body_bytes: usize,
    pub concurrency_limiter: Arc<Semaphore>,
    pub tier_limiters: HashMap<String, Arc<Semaphore>>,
    pub draining: AtomicBool,
    pub task_tracker: Arc<ActiveTaskTracker>,
    pub shutdown_grace_secs: u64,
}

impl ProxyState {
    pub async fn from_config(cfg: ProxyConfig) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .pool_max_idle_per_host(256)
            .pool_idle_timeout(Duration::from_secs(
                cfg.policy.timeouts.pool_idle_timeout_secs,
            ))
            .tcp_keepalive(Duration::from_secs(cfg.policy.timeouts.tcp_keepalive_secs))
            .connect_timeout(Duration::from_millis(
                cfg.policy.timeouts.connect_timeout_ms,
            ))
            .tcp_nodelay(true)
            .build()
            .expect("failed to build reqwest client");

        let cache = PrefixCache::connect_redis(
            cfg.redis_url.as_deref(),
            cfg.policy.cache.enabled,
            cfg.policy.cache.ttl_seconds,
            cfg.policy.cache.prefix_window_messages,
            cfg.policy.cache.canonicalization,
        )
        .await;

        let router_client = RouterClient::new(
            http.clone(),
            &cfg.brain_url,
            cfg.policy.cascade.brain_timeout_ms,
            cfg.policy.cascade.safe_default_tier.clone(),
        );

        let tier_names: Vec<String> = cfg.policy.tiers.keys().cloned().collect();
        let circuit_breakers = Arc::new(CircuitBreakerRegistry::new(
            cfg.policy.circuit_breaker.clone(),
            tier_names.clone(),
        ));
        let retry_budget = Arc::new(RetryBudget::new(
            cfg.policy.retry.retry_budget_ratio,
            cfg.policy.retry.min_retries_per_sec,
        ));
        let mut tier_limiters = HashMap::new();
        for (name, tcfg) in &cfg.policy.tiers {
            tier_limiters.insert(
                name.clone(),
                Arc::new(Semaphore::new(tcfg.max_concurrency.max(1))),
            );
        }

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
            retry_budget,
            cancel_registry: Arc::new(CancellationRegistry::new()),
            metrics,
            http,
            allow_test_hooks: cfg.allow_test_hooks,
            auth: cfg.auth,
            cors_allowed_origins: cfg.cors_allowed_origins,
            max_body_bytes: cfg.max_body_bytes,
            concurrency_limiter: Arc::new(Semaphore::new(cfg.max_concurrent_requests.max(1))),
            tier_limiters,
            draining: AtomicBool::new(false),
            task_tracker: Arc::new(ActiveTaskTracker::default()),
            shutdown_grace_secs: cfg.shutdown_grace_secs,
        })
    }

    pub fn begin_drain(&self) {
        self.draining.store(true, Ordering::Release);
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    pub fn new_for_test(policy: RoutingPolicy, cache: PrefixCache, brain_url: &str) -> Arc<Self> {
        Self::new_for_test_with_options(
            policy,
            cache,
            brain_url,
            false,
            AuthConfig::disabled_local(),
        )
    }

    pub fn new_for_test_with_options(
        policy: RoutingPolicy,
        cache: PrefixCache,
        brain_url: &str,
        allow_test_hooks: bool,
        auth: AuthConfig,
    ) -> Arc<Self> {
        Self::new_for_test_full(
            policy,
            cache,
            brain_url,
            allow_test_hooks,
            auth,
            4 * 1024 * 1024,
            4096,
        )
    }

    pub fn new_for_test_full(
        policy: RoutingPolicy,
        cache: PrefixCache,
        brain_url: &str,
        allow_test_hooks: bool,
        auth: AuthConfig,
        max_body_bytes: usize,
        max_concurrent_requests: usize,
    ) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(policy.timeouts.connect_timeout_ms))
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
        let circuit_breakers = Arc::new(CircuitBreakerRegistry::new(
            policy.circuit_breaker.clone(),
            tier_names.clone(),
        ));
        let retry_budget = Arc::new(RetryBudget::new(
            policy.retry.retry_budget_ratio,
            policy.retry.min_retries_per_sec,
        ));
        let mut tier_limiters = HashMap::new();
        for (name, tcfg) in &policy.tiers {
            tier_limiters.insert(
                name.clone(),
                Arc::new(Semaphore::new(tcfg.max_concurrency.max(1))),
            );
        }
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
            retry_budget,
            cancel_registry: Arc::new(CancellationRegistry::new()),
            metrics,
            http,
            allow_test_hooks,
            auth,
            cors_allowed_origins: default_cors_origins(),
            max_body_bytes,
            concurrency_limiter: Arc::new(Semaphore::new(max_concurrent_requests.max(1))),
            tier_limiters,
            draining: AtomicBool::new(false),
            task_tracker: Arc::new(ActiveTaskTracker::default()),
            shutdown_grace_secs: 5,
        })
    }
}

struct InflightGuard {
    metrics: Arc<LoomMetrics>,
    _task_guard: ActiveTaskGuard,
    _concurrency_permit: tokio::sync::OwnedSemaphorePermit,
}

impl InflightGuard {
    fn new(
        metrics: Arc<LoomMetrics>,
        task_guard: ActiveTaskGuard,
        concurrency_permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Self {
        metrics.inflight_requests.inc();
        Self {
            metrics,
            _task_guard: task_guard,
            _concurrency_permit: concurrency_permit,
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.metrics.inflight_requests.dec();
    }
}

#[allow(clippy::too_many_arguments)]
fn attach_loom_headers(
    headers: &mut HeaderMap,
    cache_status: &str,
    tier: &str,
    decision_source: &str,
    latency_ms: f64,
    cost_saved_usd: f64,
    cost_status: &str,
    request_id: &str,
) {
    let pairs = [
        ("x-request-id", request_id.to_string()),
        ("x-loom-cache", cache_status.to_string()),
        ("x-loom-tier", tier.to_string()),
        ("x-loom-decision-source", decision_source.to_string()),
        ("x-loom-latency-ms", format!("{latency_ms:.3}")),
        ("x-loom-cost-saved-usd", format!("{cost_saved_usd:.6}")),
        ("x-loom-cost-status", cost_status.to_string()),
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

fn openai_error_response(
    status: StatusCode,
    message: &str,
    err_type: &str,
    code: &str,
    request_id: &str,
) -> Response {
    let mut resp = (
        status,
        Json(json!({
            "error": {
                "message": message,
                "type": err_type,
                "param": null,
                "code": code
            }
        })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(request_id) {
        resp.headers_mut()
            .insert(HeaderName::from_static("x-request-id"), val);
    }
    resp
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
                .unwrap_or(0);
            return (p, c);
        }
    }
    (fallback_prompt, 0)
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

fn flush_failover_hops(
    metrics: &LoomMetrics,
    failed_hops: &mut Vec<(String, String)>,
    winner: &str,
) {
    if failed_hops.is_empty() {
        return;
    }
    for idx in 0..failed_hops.len() {
        let (ref from_tier, ref reason) = failed_hops[idx];
        let to_tier = if idx + 1 < failed_hops.len() {
            failed_hops[idx + 1].0.as_str()
        } else {
            winner
        };
        metrics
            .failover_total
            .with_label_values(&[from_tier.as_str(), to_tier, reason.as_str()])
            .inc();
    }
    failed_hops.clear();
}

pub async fn healthz(State(state): State<Arc<ProxyState>>) -> impl IntoResponse {
    let redis_ok = state.cache.ping().await;
    let breakers = state.circuit_breakers.snapshot();
    Json(json!({
        "status": "ok",
        "redis_connected": redis_ok,
        "draining": state.is_draining(),
        "active_requests": state.task_tracker.active(),
        "circuit_breakers": breakers,
    }))
}

/// Readiness probe that immediately returns 503 when draining on SIGTERM/SIGINT (LOOM-RUST-007).
pub async fn readyz(State(state): State<Arc<ProxyState>>) -> Response {
    if state.is_draining() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "draining",
                "active_requests": state.task_tracker.active(),
            })),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "status": "ready",
            "redis_connected": state.cache.ping().await,
        })),
    )
        .into_response()
}

pub async fn metrics_handler(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let body = state.metrics.render_prometheus();
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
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

    // 0a. Gateway authentication & TenantContext resolution (LOOM-SEC-003)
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

    let span = tracing::info_span!(
        "chat_completions",
        request_id = %request_id,
        tenant_id = %tenant.tenant_id,
        session_id = session_id.as_deref().unwrap_or("")
    );

    chat_completions_inner(state, headers, body, request_id, tenant, session_id)
        .instrument(span)
        .await
}

async fn chat_completions_inner(
    state: Arc<ProxyState>,
    headers: HeaderMap,
    body: Body,
    request_id: String,
    tenant: crate::auth::TenantContext,
    session_id: Option<String>,
) -> Response {
    let total_start = Instant::now();
    let total_deadline =
        total_start + Duration::from_millis(state.policy.timeouts.total_request_timeout_ms);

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

    // 0c. Bounded body read with standardized OpenAI 413 / 400 JSON errors (LOOM-RUST-008, LOOM-RUST-015)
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

    let req: ChatCompletionRequest = match serde_json::from_slice(&raw_body) {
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

    // Tenant-scoped session cancellation with server-generated monotonic token ID (LOOM-SEC-004)
    let (cancel_guard, cancelled_prior) = state
        .cancel_registry
        .register(&tenant.tenant_id, session_id);
    if cancelled_prior {
        state.metrics.stale_requests_cancelled_total.inc();
    }
    let cancel_token = cancel_guard.token();

    let bypass_hdr_name = state.policy.cache.bypass_header.to_ascii_lowercase();
    let caller_bypass = is_truthy_header(&headers, &bypass_hdr_name);
    let allow_stochastic = state.policy.cache.cache_stochastic
        || is_truthy_header(&headers, "x-loom-cache-stochastic");
    let stochastic_bypass = req.is_explicitly_stochastic() && !allow_stochastic;

    let force_low_confidence =
        state.allow_test_hooks && is_truthy_header(&headers, "x-loom-test-force-low-confidence");

    // 1. Sub-ms edge prompt-injection pre-screen BEFORE cache lookup (LOOM-SEC-001)
    let edge_res = if state.policy.cascade.block_on_prompt_injection {
        screen_messages(
            &req.messages,
            state.policy.cascade.injection_probability_threshold,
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
        &state.policy.version,
        &state.policy.cache.safety_policy_epoch,
        &req,
    );

    let cache_bypass = caller_bypass || stochastic_bypass || edge_res.suspicious;

    // 2. Prefix-aware Redis cache lookup (skipped when bypass, disabled, stochastic, or suspicious)
    let mut cache_status: &'static str = if cache_bypass || !state.policy.cache.enabled {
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
                    "final",
                    &request_id,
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

    // 3. Control Plane 3-tier decision cascade (measured in dedicated decision_latency_ms histogram)
    let decide_start = Instant::now();
    let remaining_for_decide = total_deadline.saturating_duration_since(Instant::now());
    let decision = match state
        .router_client
        .decide(
            &req,
            &request_id,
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
                cache_status,
                "cancelled",
                "safe_default",
                total_start.elapsed().as_secs_f64() * 1000.0,
                0.0,
                "final",
                &request_id,
            );
            return resp;
        }
    };
    let decision_ms = decide_start.elapsed().as_secs_f64() * 1000.0;
    state.metrics.decision_latency_ms.observe(decision_ms);

    // Degraded security mode enforcement when control plane returned safe_default (LOOM-SEC-001)
    let is_safe_default = decision.decision_source == "safe_default";
    if is_safe_default {
        cache_status = "BYPASS";
        match state.policy.cascade.degraded_security_mode {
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
                    "BYPASS",
                    "blocked",
                    "safe_default",
                    overhead_ms,
                    0.0,
                    "final",
                    &request_id,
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
                    "BYPASS",
                    "blocked",
                    "edge_guard",
                    overhead_ms,
                    0.0,
                    "final",
                    &request_id,
                );
                return resp;
            }
            _ => {}
        }
    }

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
                    "param": null,
                    "code": "prompt_injection_blocked",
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
            "final",
            &request_id,
        );
        return resp;
    }

    let should_write_cache = !cache_bypass && !is_safe_default && state.policy.cache.enabled;

    // 4. Upstream forwarding with lock-free circuit breaker, retry budget, deadline budget, and zero-clone serialization
    state.retry_budget.record_request();

    let candidates: Vec<String> = build_candidate_chain(&state.policy, &decision.tier)
        .into_iter()
        .filter(|t| tenant.allows_tier(t))
        .collect();
    let mut failed_hops: Vec<(String, String)> = Vec::new();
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

    for (attempt_idx, tier) in candidates.into_iter().enumerate() {
        // Check end-to-end request deadline budget before each failover hop (LOOM-RUST-006)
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

        // On failover retries (attempt_idx > 0), enforce sliding-window retry budget (LOOM-REL-004)
        if attempt_idx > 0 && !state.retry_budget.try_consume_retry() {
            state.metrics.retry_budget_exhausted_total.inc();
            tracing::warn!(%tier, "Retry budget exhausted; halting further failover hops");
            break;
        }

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

        let Some(tier_cfg) = state.policy.tiers.get(&tier) else {
            permit.disarm();
            continue;
        };

        // Per-tier upstream concurrency limit (LOOM-RUST-008)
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
                .unwrap_or(state.policy.timeouts.ttft_timeout_ms),
        )
        .min(remaining_budget);

        // Zero-clone borrowed upstream serialization view (LOOM-RUST-009)
        let upstream_view = req.as_upstream_view(&tier_cfg.model_id);
        let mut req_builder = state
            .http
            .post(&tier_cfg.upstream_url)
            .header("x-loom-target-tier", &tier)
            .header("x-request-id", &request_id)
            .json(&upstream_view);

        if let Some(ref fs) = force_status_hdr {
            req_builder = req_builder.header("x-mock-force-status", fs);
        }
        if let Some(ref ft) = force_tier_hdr {
            req_builder = req_builder.header("x-mock-force-tier", ft);
        }

        let up_start = Instant::now();
        let send_res = tokio::select! {
            _ = cancel_token.cancelled() => {
                drop(permit);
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
                    cache_status,
                    "cancelled",
                    &decision.decision_source,
                    total_start.elapsed().as_secs_f64() * 1000.0,
                    0.0,
                    "final",
                    &request_id,
                );
                return resp;
            }
            res = tokio::time::timeout(hop_ttft, req_builder.send()) => res,
        };

        let upstream_resp = match send_res {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
                tracing::warn!(%tier, error = %e, "Upstream transport error; triggering failover");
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
                tracing::warn!(%tier, "Upstream TTFT header timeout; triggering failover");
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

        let status = upstream_resp.status();
        let status_u16 = status.as_u16();
        let status_label = status_u16.to_string();

        if matches!(status_u16, 429 | 500 | 502 | 503 | 504) {
            upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
            let st = permit.record_failure();
            state
                .metrics
                .circuit_breaker_state
                .with_label_values(&[&tier])
                .set(st.as_metric_value());
            failed_hops.push((tier, format!("http_{status_u16}")));
            continue;
        }

        if !status.is_success() {
            let st = permit.disarm();
            state
                .metrics
                .circuit_breaker_state
                .with_label_values(&[&tier])
                .set(st.as_metric_value());
            if matches!(status_u16, 401 | 403) {
                state
                    .metrics
                    .provider_auth_errors_total
                    .with_label_values(&[&tier, &status_label])
                    .inc();
            }

            let content_type = upstream_resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            let err_bytes = upstream_resp.bytes().await.unwrap_or_default();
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
                "BYPASS",
                &tier,
                &decision.decision_source,
                overhead_ms,
                0.0,
                "final",
                &request_id,
            );
            return resp;
        }

        let prompt_est = req.estimate_prompt_tokens();

        if req.stream {
            let mut byte_stream = upstream_resp.bytes_stream();
            let mut validator = SseStreamValidator::new(state.policy.cache.max_entry_bytes);
            let mut initial_chunks: Vec<Bytes> = Vec::new();
            let mut stream_eof_before_spawn = false;
            let mut early_fail_reason: Option<&'static str> = None;

            let peek_timeout = Duration::from_millis(
                tier_cfg
                    .ttft_timeout_ms
                    .unwrap_or(state.policy.timeouts.ttft_timeout_ms),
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
                            cache_status,
                            "cancelled",
                            &decision.decision_source,
                            total_start.elapsed().as_secs_f64() * 1000.0,
                            0.0,
                            "final",
                            &request_id,
                        );
                        return resp;
                    }
                    chunk = tokio::time::timeout(peek_timeout, byte_stream.next()) => chunk,
                };

                match next_res {
                    Ok(Some(Ok(bytes))) => {
                        validator.push_chunk(&bytes);
                        if validator.saw_error() {
                            early_fail_reason = Some("sse_early_error");
                            break;
                        }
                        initial_chunks.push(bytes);
                    }
                    Ok(Some(Err(_))) => {
                        early_fail_reason = Some("sse_early_transport_error");
                        break;
                    }
                    Ok(None) => {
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

            flush_failover_hops(&state.metrics, &mut failed_hops, &tier);

            upstream_total_ms += up_start.elapsed().as_secs_f64() * 1000.0;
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
            let policy_clone = state.policy.clone();
            let metrics_clone = Arc::clone(&state.metrics);
            let cb_clone = Arc::clone(&state.circuit_breakers);
            let token_for_stream = cancel_token.clone();
            let stream_idle_timeout =
                Duration::from_millis(state.policy.timeouts.stream_idle_timeout_ms);
            let client_write_timeout =
                Duration::from_millis(state.policy.timeouts.client_write_timeout_ms);
            let stream_span = tracing::Span::current();

            tokio::spawn(
                async move {
                    let _guard = cancel_guard;
                    let _inflight = inflight_guard;
                    let _tier_permit = tier_sem_permit;
                    let mut completed_cleanly = true;

                    for bytes in initial_chunks {
                        match tokio::time::timeout(client_write_timeout, tx.send(Ok(bytes))).await {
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
                                    break;
                                }
                                _ = tx.closed() => {
                                    // Client disconnected — drop upstream byte_stream immediately (LOOM-REL-003)
                                    completed_cleanly = false;
                                    break;
                                }
                                maybe_chunk = tokio::time::timeout(step_timeout, byte_stream.next()) => {
                                    match maybe_chunk {
                                        Ok(Some(Ok(bytes))) => {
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
                                            // Slow-consumer write timeout prevents SSE Slowloris (LOOM-REL-006)
                                            match tokio::time::timeout(client_write_timeout, tx.send(Ok(bytes))).await {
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
                                            validator.finish();
                                            break;
                                        }
                                        Err(_) => {
                                            // Upstream SSE idle timeout (LOOM-RUST-006)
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
                                            let err_evt = format!(
                                                "event: error\ndata: {}\n\n",
                                                json!({
                                                    "error": {
                                                        "message": "upstream SSE stream idle timeout",
                                                        "type": "stream_timeout",
                                                        "param": null,
                                                        "code": "stream_idle_timeout"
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
                                    }
                                }
                            }
                        }
                    }

                    let (actual_prompt, actual_completion) = validator.usage_or_estimate(prompt_est);
                    if completed_cleanly
                        && (actual_completion > 0 || validator.is_complete_and_cacheable())
                    {
                        let actual_saved = policy_clone.compute_cost_saved_usd(
                            &tier_clone,
                            false,
                            actual_prompt,
                            actual_completion,
                        );
                        metrics_clone.cost_saved_usd_total.inc_by(actual_saved);
                    }

                    if completed_cleanly
                        && should_write_cache
                        && validator.is_complete_and_cacheable()
                    {
                        let payload = CachedPayload {
                            tier: tier_clone,
                            is_stream: true,
                            json_body: None,
                            sse_chunks: Some(validator.into_frames()),
                            prompt_tokens: actual_prompt,
                            completion_tokens: actual_completion,
                        };
                        if let Err(e) = cache_clone.put_full_and_prefix(&keys_clone, &payload).await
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

            attach_loom_headers(
                resp.headers_mut(),
                cache_status,
                &tier,
                &decision.decision_source,
                overhead_ms,
                0.0,
                "pending",
                &request_id,
            );
            return resp;
        } else {
            // Cancel-safe & deadline-bounded non-streaming body read (LOOM-REL-003, LOOM-RUST-006)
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
                        cache_status,
                        "cancelled",
                        &decision.decision_source,
                        total_start.elapsed().as_secs_f64() * 1000.0,
                        0.0,
                        "final",
                        &request_id,
                    );
                    return resp;
                }
                res = tokio::time::timeout(body_budget, upstream_resp.bytes()) => res,
            };

            let body_bytes = match body_res {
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
                    // Duplicate-billing guard: do NOT retry after upstream already accepted & returned 200
                    // unless explicitly opted in via retry_on_body_read_error (LOOM-REL-004).
                    if state.policy.retry.retry_on_body_read_error {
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
                            cache_status,
                            &tier,
                            &decision.decision_source,
                            overhead_ms,
                            0.0,
                            "final",
                            &request_id,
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

            let st = permit.record_success();
            state
                .metrics
                .circuit_breaker_state
                .with_label_values(&[&tier])
                .set(st.as_metric_value());

            flush_failover_hops(&state.metrics, &mut failed_hops, &tier);

            let (prompt_tokens, completion_tokens) = extract_usage_tokens(&body_bytes, prompt_est);
            let cost_saved =
                state
                    .policy
                    .compute_cost_saved_usd(&tier, false, prompt_tokens, completion_tokens);

            if should_write_cache && body_bytes.len() <= state.policy.cache.max_entry_bytes {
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
                .with_label_values(&[
                    &tier,
                    &decision.decision_source,
                    cache_status,
                    &status_label,
                ])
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
                "final",
                &request_id,
            );
            return resp;
        }
    }

    // All candidate tiers exhausted or deadline/retry budget hit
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
        cache_status,
        &decision.tier,
        &decision.decision_source,
        overhead_ms,
        0.0,
        "final",
        &request_id,
    );
    resp
}
