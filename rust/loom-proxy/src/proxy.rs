use arc_swap::ArcSwap;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio_stream::wrappers::ReceiverStream;
use tracing::Instrument;
use uuid::Uuid;

use crate::auth::{
    default_cors_origins, parse_secret_or_sha256, AuthConfig, KeyRole, TenantContext,
    VirtualKeyRecord,
};
use crate::billing::{BillingEvent, BillingSink};
use crate::cache::{
    CacheControlDirectives, CacheHitSource, CacheLookupResult, CoalescedOutcome, PrefixCache,
    SingleFlightGroup, SingleFlightSlot,
};
use crate::cancel::CancellationRegistry;
use crate::circuit_breaker::{CircuitBreakerRegistry, RetryBudget};
use crate::config::{DegradedSecurityMode, ProviderKind, ProxyConfig, RoutingPolicy};
use crate::cost::{BudgetAction, CostLedgerEntry, TenantBudgetLedger, UsageBreakdown};
use crate::distributed::DistributedStateSync;
use crate::edge_guard::screen_messages;
use crate::egress::{redact_egress_text, screen_tool_outputs, StreamEgressRedactor};
use crate::engine_probe::spawn_engine_probe_loop;
use crate::metrics::LoomMetrics;
use crate::providers::{
    build_openai_payload_with_prompt_cache_key, translate_anthropic_response_to_openai,
    translate_bedrock_response_to_openai, translate_gemini_response_to_openai,
    translate_request_to_anthropic_with_cache, translate_request_to_bedrock_converse,
    translate_request_to_gemini_with_cache, CanonicalProviderError, ProviderRegistry,
    RequiredCapabilities,
};
use crate::router_client::RouterClient;
use crate::security::{redact_secrets, TenantRateLimiter};
use crate::sigv4::sign_aws_sigv4;
use crate::sse::SseStreamValidator;
use crate::tls::TlsClientConfig;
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

/// Lock-free ratio-bounded budget controlling speculative hedged requests (`LOOM-REL-007`).
#[derive(Default)]
pub struct HedgeBudget {
    total_eligible: std::sync::atomic::AtomicU64,
    hedged_issued: std::sync::atomic::AtomicU64,
}

impl HedgeBudget {
    pub fn record_eligible(&self) {
        self.total_eligible.fetch_add(1, Ordering::Relaxed);
    }

    pub fn try_acquire(&self, max_ratio: f64) -> bool {
        if max_ratio <= 0.0 {
            return false;
        }
        let total = self.total_eligible.load(Ordering::Relaxed).max(1);
        loop {
            let cur = self.hedged_issued.load(Ordering::Acquire);
            if max_ratio < 1.0 && ((cur + 1) as f64 / total as f64) > max_ratio {
                return false;
            }
            if self
                .hedged_issued
                .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }
}

pub struct ProxyState {
    pub policy: ArcSwap<RoutingPolicy>,
    pub policy_path: String,
    pub allow_private_upstreams: bool,
    pub cache: PrefixCache,
    pub singleflight: SingleFlightGroup,
    pub router_client: RouterClient,
    pub providers: ArcSwap<ProviderRegistry>,
    pub circuit_breakers: Arc<CircuitBreakerRegistry>,
    pub retry_budget: Arc<RetryBudget>,
    pub hedge_budget: Arc<HedgeBudget>,
    pub cancel_registry: Arc<CancellationRegistry>,
    pub rate_limiter: Arc<TenantRateLimiter>,
    pub budget_ledger: Arc<TenantBudgetLedger>,
    pub billing_sink: BillingSink,
    pub distributed_sync: DistributedStateSync,
    pub metrics: Arc<LoomMetrics>,
    pub allow_test_hooks: bool,
    pub embedded_router: bool,
    pub egress_redaction_enabled: bool,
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
    pub fn current_policy(&self) -> Arc<RoutingPolicy> {
        self.policy.load_full()
    }

    pub fn current_providers(&self) -> Arc<ProviderRegistry> {
        self.providers.load_full()
    }

    /// Atomically reloads routing policy and provider registry from YAML string with zero downtime
    /// (LOOM-RUST-011). Invalid YAML or schema errors leave active policy untouched.
    pub fn reload_policy_from_yaml(&self, yaml: &str) -> Result<String, String> {
        let new_policy = RoutingPolicy::from_yaml_str(yaml)
            .map_err(|e| format!("policy validation failed: {e}"))?;
        let new_providers =
            ProviderRegistry::from_policy(&new_policy, self.allow_private_upstreams);
        let ver = new_policy.version.clone();
        self.policy.store(Arc::new(new_policy));
        self.providers.store(Arc::new(new_providers));
        self.metrics.config_reloads_total.inc();
        Ok(ver)
    }

    pub fn reload_policy_from_disk(&self) -> Result<String, String> {
        let raw = std::fs::read_to_string(&self.policy_path)
            .map_err(|e| format!("failed reading {}: {e}", self.policy_path))?;
        self.reload_policy_from_yaml(&raw)
    }

    pub async fn from_config(cfg: ProxyConfig) -> Arc<Self> {
        // Dedicated isolated control-plane HTTP pool with optional custom CA / mTLS (LOOM-RUST-014, LOOM-SEC-012).
        let tls_cfg = TlsClientConfig::from_env();
        let brain_builder = reqwest::Client::builder()
            .pool_max_idle_per_host(64)
            .pool_idle_timeout(Duration::from_secs(
                cfg.policy.timeouts.pool_idle_timeout_secs,
            ))
            .tcp_keepalive(Duration::from_secs(cfg.policy.timeouts.tcp_keepalive_secs))
            .connect_timeout(Duration::from_millis(
                cfg.policy.timeouts.connect_timeout_ms.min(1500),
            ))
            .tcp_nodelay(true);
        let brain_http = tls_cfg
            .apply_to_builder(brain_builder)
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "Falling back to default control-plane TLS builder");
                reqwest::Client::builder().tcp_nodelay(true)
            })
            .build()
            .expect("failed to build control-plane reqwest client");

        let providers = Arc::new(ProviderRegistry::from_policy(
            &cfg.policy,
            cfg.allow_private_upstreams,
        ));

        if let Some(min_probe_secs) = cfg
            .policy
            .tiers
            .values()
            .filter_map(|t| t.engine_probe_interval_secs)
            .min()
        {
            spawn_engine_probe_loop(Arc::clone(&providers), min_probe_secs);
        }

        let cache =
            PrefixCache::connect_with_policy(cfg.redis_url.as_deref(), &cfg.policy.cache).await;
        let distributed_sync =
            DistributedStateSync::connect(cfg.redis_url.clone(), cfg.distributed_sync_enabled)
                .await;

        let router_client = RouterClient::new_with_internal_token(
            brain_http,
            &cfg.brain_url,
            cfg.policy.cascade.brain_timeout_ms,
            cfg.policy.cascade.safe_default_tier.clone(),
            cfg.internal_auth_token.clone(),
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

        let billing_sink = BillingSink::new(cfg.billing_jsonl_path, 200);

        let state = Arc::new(Self {
            policy: ArcSwap::from_pointee(cfg.policy),
            policy_path: cfg.policy_path,
            allow_private_upstreams: cfg.allow_private_upstreams,
            cache,
            singleflight: SingleFlightGroup::new(),
            router_client,
            providers: ArcSwap::from(providers),
            circuit_breakers,
            retry_budget,
            hedge_budget: Arc::new(HedgeBudget::default()),
            cancel_registry: Arc::new(CancellationRegistry::new()),
            rate_limiter: Arc::new(TenantRateLimiter::new()),
            budget_ledger: Arc::new(TenantBudgetLedger::new()),
            billing_sink,
            distributed_sync,
            metrics,
            allow_test_hooks: cfg.allow_test_hooks,
            embedded_router: cfg.embedded_router,
            egress_redaction_enabled: cfg.egress_redaction_enabled,
            auth: cfg.auth,
            cors_allowed_origins: cfg.cors_allowed_origins,
            max_body_bytes: cfg.max_body_bytes,
            concurrency_limiter: Arc::new(Semaphore::new(cfg.max_concurrent_requests.max(1))),
            tier_limiters,
            draining: AtomicBool::new(false),
            task_tracker: Arc::new(ActiveTaskTracker::default()),
            shutdown_grace_secs: cfg.shutdown_grace_secs,
        });

        // Background cross-replica key revocation pull loop when distributed sync is enabled (LOOM-RUST-013)
        if state.distributed_sync.is_enabled() {
            let st_clone = Arc::clone(&state);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(5));
                loop {
                    ticker.tick().await;
                    let revoked_ids = st_clone.distributed_sync.pull_revoked_keys().await;
                    for kid in revoked_ids {
                        st_clone.auth.revoke_key(&kid, "distributed-sync");
                    }
                }
            });
        }

        state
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
        let brain_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(policy.timeouts.connect_timeout_ms))
            .tcp_nodelay(true)
            .build()
            .expect("test brain reqwest client");
        let providers = Arc::new(ProviderRegistry::from_policy(&policy, true));
        let router_client = RouterClient::new(
            brain_http,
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
            policy: ArcSwap::from_pointee(policy),
            policy_path: "configs/routing_policy.yaml".to_string(),
            allow_private_upstreams: true,
            cache,
            singleflight: SingleFlightGroup::new(),
            router_client,
            providers: ArcSwap::from(providers),
            circuit_breakers,
            retry_budget,
            hedge_budget: Arc::new(HedgeBudget::default()),
            cancel_registry: Arc::new(CancellationRegistry::new()),
            rate_limiter: Arc::new(TenantRateLimiter::new()),
            budget_ledger: Arc::new(TenantBudgetLedger::new()),
            billing_sink: BillingSink::in_memory_only(200),
            distributed_sync: DistributedStateSync::disabled(),
            metrics,
            allow_test_hooks,
            embedded_router: false,
            egress_redaction_enabled: false,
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

/// Extracts or mints a W3C `traceparent` header (`00-<32hex>-<16hex>-01`) for distributed tracing (LOOM-INFRA-002).
fn extract_or_mint_traceparent(headers: &HeaderMap) -> String {
    if let Some(tp) = headers
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        if tp.len() >= 55 && tp.starts_with("00-") {
            return tp.to_string();
        }
    }
    let trace_id = Uuid::new_v4().simple().to_string();
    let span_id = &Uuid::new_v4().simple().to_string()[..16];
    format!("00-{trace_id}-{span_id}-01")
}

struct LoomHeaders<'a> {
    cache_status: &'a str,
    tier: &'a str,
    decision_source: &'a str,
    latency_ms: f64,
    cost_saved_usd: f64,
    actual_cost_usd: f64,
    decision_cost_usd: f64,
    cost_status: &'a str,
    request_id: &'a str,
    budget_action: Option<&'a str>,
}

fn attach_loom_headers(headers: &mut HeaderMap, h: LoomHeaders<'_>) {
    attach_loom_headers_with_privacy(headers, h, false, None, None, None);
}

fn attach_loom_headers_with_privacy(
    headers: &mut HeaderMap,
    h: LoomHeaders<'_>,
    hide_cache_headers: bool,
    traceparent: Option<&str>,
    confidence: Option<f64>,
    escalation_reason: Option<&str>,
) {
    let mut pairs = vec![
        ("x-request-id", h.request_id.to_string()),
        ("x-loom-tier", h.tier.to_string()),
        ("x-loom-decision-source", h.decision_source.to_string()),
        ("x-loom-latency-ms", format!("{:.3}", h.latency_ms)),
        ("x-loom-cost-saved-usd", format!("{:.6}", h.cost_saved_usd)),
        (
            "x-loom-actual-cost-usd",
            format!("{:.6}", h.actual_cost_usd),
        ),
        (
            "x-loom-decision-cost-usd",
            format!("{:.6}", h.decision_cost_usd),
        ),
        ("x-loom-net-saved-usd", format!("{:.6}", h.cost_saved_usd)),
        ("x-loom-cost-status", h.cost_status.to_string()),
    ];
    if !hide_cache_headers {
        pairs.push(("x-loom-cache", h.cache_status.to_string()));
    }
    if let Some(ba) = h.budget_action {
        pairs.push(("x-loom-budget-action", ba.to_string()));
    }
    if let Some(tp) = traceparent {
        pairs.push(("traceparent", tp.to_string()));
    }
    if let Some(conf) = confidence {
        pairs.push(("x-loom-decision-confidence", format!("{conf:.4}")));
    }
    if let Some(reason) = escalation_reason {
        if !reason.is_empty() {
            pairs.push(("x-loom-escalation-reason", reason.to_string()));
        }
    }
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
    // Include any remaining configured tiers as final capability-filtered backup
    for k in policy.tiers.keys() {
        if !chain.contains(k) {
            chain.push(k.clone());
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

/// `GET /v1/models` returning OpenAI ListModels JSON with virtual `"auto"` alias + tier models (LOOM-PROVIDER-005).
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
    match rb.send().await {
        Ok(up) => {
            let status = up.status();
            let ct = up
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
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

#[derive(Deserialize)]
pub struct RevokeKeyRequest {
    pub key_id: String,
}

#[derive(Deserialize)]
pub struct RotateKeyRequest {
    pub old_key_id: Option<String>,
    pub grace_window_secs: Option<u64>,
    pub new_key_id: String,
    pub tenant_id: String,
    pub role: Option<KeyRole>,
    pub secret_or_sha256: String,
    pub max_budget_usd: Option<f64>,
    pub soft_budget_usd: Option<f64>,
    pub rate_limit_rpm: Option<u32>,
}

pub async fn admin_revoke_key(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<RevokeKeyRequest>,
) -> Response {
    let admin = match state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };
    let revoked = state.auth.revoke_key(&req.key_id, &admin.key_id);
    if revoked && state.distributed_sync.is_enabled() {
        let _ = state
            .distributed_sync
            .publish_revoked_key(&req.key_id)
            .await;
    }
    (
        StatusCode::OK,
        Json(json!({"key_id": req.key_id, "revoked": revoked})),
    )
        .into_response()
}

pub async fn admin_rotate_key(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<RotateKeyRequest>,
) -> Response {
    let admin = match state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };
    let Some(digest) = parse_secret_or_sha256(&req.secret_or_sha256) else {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            "Invalid secret or sha256:<64-hex> digest.",
            "invalid_request_error",
            "invalid_key_material",
            "admin-rotate",
        );
    };
    let rec = VirtualKeyRecord {
        key_id: req.new_key_id.clone(),
        cache_namespace: req.tenant_id.clone(),
        tenant_id: req.tenant_id,
        role: req.role.unwrap_or(KeyRole::Inference),
        key_sha256: digest,
        allowed_tiers: None,
        soft_budget_usd: req.soft_budget_usd,
        max_budget_usd: req.max_budget_usd,
        rate_limit_rpm: req.rate_limit_rpm,
        rate_limit_tpm: None,
        expires_at_epoch_secs: None,
        revoked: false,
    };
    state.auth.rotate_key(
        req.old_key_id.as_deref(),
        req.grace_window_secs.unwrap_or(300),
        rec,
        &admin.key_id,
    );
    (
        StatusCode::OK,
        Json(json!({"status": "rotated", "new_key_id": req.new_key_id})),
    )
        .into_response()
}

pub async fn admin_audit_log(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        return *resp;
    }
    let events = state.auth.recent_audit_events();
    (StatusCode::OK, Json(json!({"events": events}))).into_response()
}

#[derive(Deserialize, Default)]
pub struct ReloadPolicyRequest {
    pub yaml: Option<String>,
}

/// `POST /admin/reload` atomically swaps routing policy & provider registry via ArcSwap (LOOM-RUST-011).
pub async fn admin_reload_policy(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        return *resp;
    }
    let req: ReloadPolicyRequest = if body.is_empty() {
        ReloadPolicyRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => {
                return openai_error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Invalid reload payload: {e}"),
                    "invalid_request_error",
                    "invalid_json",
                    "admin-reload",
                );
            }
        }
    };
    let res = match req.yaml {
        Some(ref y) => state.reload_policy_from_yaml(y),
        None => state.reload_policy_from_disk(),
    };
    match res {
        Ok(version) => (
            StatusCode::OK,
            Json(json!({
                "status": "reloaded",
                "version": version,
                "reload_count": state.metrics.config_reloads_total.get(),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"status": "rejected", "error": err})),
        )
            .into_response(),
    }
}

/// `GET /admin/policy` returns the active redacted routing policy for the Operations Console (LOOM-UI-002).
pub async fn admin_policy(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let policy = state.current_policy();
    (
        StatusCode::OK,
        Json(json!({
            "version": policy.version,
            "baseline_tier": policy.baseline_tier,
            "cascade": policy.cascade,
            "cache": policy.cache,
            "circuit_breaker": policy.circuit_breaker,
            "timeouts": policy.timeouts,
            "retry": policy.retry,
            "tiers": policy.tiers,
            "providers": policy.providers.iter().map(|(k, v)| (k.clone(), json!({
                "kind": v.kind,
                "base_url": v.base_url,
                "has_api_key": v.api_key_env.is_some() || v.api_key_file.is_some(),
                "pool_max_idle_per_host": v.pool_max_idle_per_host
            }))).collect::<serde_json::Map<String, Value>>(),
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct PolicyValidateRequest {
    pub yaml: String,
}

/// `POST /admin/policy/validate` validates YAML routing policies without mutating live traffic (LOOM-UI-004).
pub async fn admin_policy_validate(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<PolicyValidateRequest>,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    match RoutingPolicy::from_yaml_str(&req.yaml) {
        Ok(p) => (
            StatusCode::OK,
            Json(json!({
                "valid": true,
                "version": p.version,
                "tier_count": p.tiers.len(),
                "provider_count": p.providers.len(),
                "errors": []
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::OK,
            Json(json!({
                "valid": false,
                "errors": [e.to_string()]
            })),
        )
            .into_response(),
    }
}

/// `GET /admin/providers/health` exposes live endpoint pool EWMA TTFT, GPU saturation, and circuit states (LOOM-UI-002, LOOM-UI-004).
pub async fn admin_providers_health(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let policy = state.current_policy();
    let providers = state.current_providers();
    let breakers = state.circuit_breakers.snapshot();
    let mut pools = Vec::new();
    let mut tier_names: Vec<&String> = policy.tiers.keys().collect();
    tier_names.sort();
    for tier in tier_names {
        let eps = providers.endpoints_for_tier(tier);
        let cb_state = match breakers.get(tier).copied() {
            Some(crate::circuit_breaker::CircuitStateLabel::Open) => "open",
            Some(crate::circuit_breaker::CircuitStateLabel::HalfOpen) => "half_open",
            _ => "closed",
        };
        for ep in eps {
            pools.push(json!({
                "tier": tier,
                "url": ep.url,
                "provider": ep.provider_name,
                "region": ep.region,
                "circuit_state": cb_state,
                "ewma_ttft_ms": (ep.ewma_ttft_ms() * 100.0).round() / 100.0,
                "inflight": ep.inflight_count(),
                "cooled_down": ep.is_cooled_down(),
                "gpu_kv_cache_usage": ep.gpu_kv_cache_usage_ratio(),
                "gpu_waiting_requests": ep.gpu_waiting_requests(),
                "gpu_saturated": ep.is_gpu_saturated(),
                "discovered_models": ep.discovered_models(),
            }));
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "redis_connected": state.cache.ping().await,
            "l1_weighted_bytes": state.cache.l1_weighted_size(),
            "cache_hits_total": state.metrics.cache_hits_total.get(),
            "l1_cache_hits_total": state.metrics.l1_cache_hits_total.get(),
            "cache_misses_total": state.metrics.cache_misses_total.get(),
            "prefix_cache_hits_total": state.metrics.prefix_cache_hits_total.get(),
            "singleflight_coalesced_total": state.metrics.singleflight_coalesced_total.get(),
            "kv_affinity_hits_total": state.metrics.kv_affinity_hits_total.get(),
            "actual_spend_usd_total": state.metrics.actual_spend_usd_total.get(),
            "net_cost_saved_usd_total": state.metrics.net_cost_saved_usd_total.get(),
            "decision_plane_cost_usd_total": state.metrics.decision_plane_cost_usd_total.get(),
            "retry_wasted_usd_total": state.metrics.retry_wasted_usd_total.get(),
            "endpoints": pools,
        })),
    )
        .into_response()
}

/// `GET /admin/traces` returns recent structured request traces & billing events (LOOM-UI-002).
pub async fn admin_traces(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let traces = state.billing_sink.recent(100);
    (StatusCode::OK, Json(json!({"traces": traces}))).into_response()
}

#[derive(Deserialize)]
pub struct CachePurgeRequest {
    pub tenant_id: String,
}

/// `POST /admin/cache/purge` performs O(1) instant logical invalidation of a tenant's cache namespace (LOOM-CACHE-010).
pub async fn admin_cache_purge(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<CachePurgeRequest>,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        return *resp;
    }
    let new_epoch = state.cache.purge_tenant_epoch(&req.tenant_id).await;
    (
        StatusCode::OK,
        Json(json!({
            "status": "purged",
            "tenant_id": req.tenant_id,
            "new_epoch": new_epoch,
        })),
    )
        .into_response()
}

/// `POST /admin/decide/explain` dry-run routing explanation with projected cost across all tiers and zero upstream LLM spend (LOOM-UI-005).
pub async fn admin_decide_explain(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<ChatCompletionRequest>,
) -> Response {
    if let Err(resp) = state
        .auth
        .authenticate_headers(&headers, KeyRole::Inference)
    {
        return *resp;
    }
    let policy = state.current_policy();
    let prompt_tokens = req.estimate_prompt_tokens();
    let est_output = req.max_completion_tokens.or(req.max_tokens).unwrap_or(256) as u64;
    let edge = screen_messages(
        &req.messages,
        policy.cascade.injection_probability_threshold,
    );
    let embedded =
        crate::fast_router::decide_embedded(&req, policy.cascade.injection_probability_threshold);
    let cancel_token = tokio_util::sync::CancellationToken::new();
    let brain_decision = if state.embedded_router {
        embedded.clone()
    } else {
        state
            .router_client
            .decide(
                &req,
                "dry-run-explain",
                None,
                false,
                Duration::from_millis(policy.cascade.brain_timeout_ms),
                &cancel_token,
            )
            .await
            .unwrap_or_else(|_| embedded.clone())
    };
    let mut tier_projections = Vec::new();
    let mut tier_names: Vec<&String> = policy.tiers.keys().collect();
    tier_names.sort();
    for tname in tier_names {
        if let Some(tcfg) = policy.tiers.get(tname) {
            tier_projections.push(json!({
                "tier": tname,
                "model_id": tcfg.model_id,
                "projected_usd": (tcfg.compute_cost_usd(prompt_tokens, est_output) * 1_000_000.0).round() / 1_000_000.0,
                "context_window": tcfg.context_window,
            }));
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "dry_run": true,
            "estimated_prompt_tokens": prompt_tokens,
            "estimated_completion_tokens": est_output,
            "edge_guard": {
                "suspicious": edge.suspicious,
                "probability": edge.probability,
                "signal": edge.matched_signal,
            },
            "selected_tier": brain_decision.tier,
            "decision_source": brain_decision.decision_source,
            "confidence": brain_decision.confidence,
            "blocked": brain_decision.blocked,
            "escalation_reason": brain_decision.escalation_reason,
            "embedded_stage1_tier": embedded.tier,
            "embedded_stage1_confidence": embedded.confidence,
            "tier_projections": tier_projections,
        })),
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

    // 0d. Per-tenant RPM/TPM rate limiting (LOOM-SEC-008)
    let rl_decision = state.rate_limiter.check_and_consume(
        &tenant.tenant_id,
        tenant.rate_limit_rpm,
        tenant.rate_limit_tpm,
        prompt_est,
    );
    if !rl_decision.allowed {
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

    // 3. Control Plane 3-tier decision cascade (or optional zero-hop embedded Rust router, LOOM-ML-005)
    let decide_start = Instant::now();
    let remaining_for_decide = total_deadline.saturating_duration_since(Instant::now());
    let mut decision = if state.embedded_router {
        crate::fast_router::decide_embedded(&req, policy.cascade.injection_probability_threshold)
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

    let candidates: Vec<String> = build_candidate_chain(&policy, &decision.tier)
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

        if attempt_idx > 0 && !state.retry_budget.try_consume_retry() {
            state.metrics.retry_budget_exhausted_total.inc();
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
        // (LOOM-PROVIDER-002, LOOM-RUST-014, LOOM-CACHE-006)
        let mut req_builder = match provider.kind {
            ProviderKind::Anthropic => {
                if inject_prompt_cache {
                    state.metrics.provider_prompt_cache_injected_total.inc();
                }
                let anth_payload = translate_request_to_anthropic_with_cache(
                    &req,
                    &tier_cfg.model_id,
                    inject_prompt_cache,
                );
                let mut rb = provider
                    .http
                    .post(&endpoint.url)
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
                    .post(&endpoint.url)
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
                    .post(&endpoint.url)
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
                    .post(&endpoint.url)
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
                    .post(&endpoint.url)
                    .header("content-type", "application/json")
                    .header("x-request-id", &request_id);
                if let (Some(ref ak), Some(ref sk)) =
                    (&provider.aws_access_key, &provider.aws_secret_key)
                {
                    let parsed = reqwest::Url::parse(&endpoint.url).ok();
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
                    .post(&endpoint.url)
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

            tokio::spawn(
                async move {
                    let _guard = cancel_guard;
                    let _inflight = inflight_guard;
                    let _tier_permit = tier_sem_permit;
                    let mut sf_leader_task = sf_leader_stream;
                    let mut completed_cleanly = true;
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
                                    break;
                                }
                                _ = tx.closed() => {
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
                            failover_hops: 0,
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
