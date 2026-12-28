use arc_swap::ArcSwap;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::auth::{default_cors_origins, AuthConfig};
use crate::billing::BillingSink;
use crate::cache::{PrefixCache, SingleFlightGroup};
use crate::cancel::CancellationRegistry;
use crate::circuit_breaker::{CircuitBreakerRegistry, RetryBudget};
use crate::config::{ProxyConfig, RoutingPolicy};
use crate::cost::TenantBudgetLedger;
use crate::distributed::DistributedStateSync;
use crate::engine_probe::spawn_engine_probe_loop;
use crate::metrics::LoomMetrics;
use crate::otel::OtelSpanExporter;
use crate::providers::ProviderRegistry;
use crate::router_client::RouterClient;
use crate::security::TenantRateLimiter;
use crate::store::ControlPlaneStore;
use crate::tls::TlsClientConfig;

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
    pub otel: OtelSpanExporter,
    pub distributed_sync: DistributedStateSync,
    pub store: ControlPlaneStore,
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

        let otel = OtelSpanExporter::from_env(brain_http.clone());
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
        let store = ControlPlaneStore::from_env();
        if store.is_enabled() {
            let persisted = store.load_virtual_keys();
            if !persisted.is_empty() {
                tracing::info!(
                    count = persisted.len(),
                    "Hydrated virtual API keys from SQLite WAL control-plane store"
                );
                cfg.auth.hydrate_persisted_keys(persisted);
            }
        }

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
            otel,
            distributed_sync,
            store,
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

    pub fn new_for_test_with_store(
        policy: RoutingPolicy,
        cache: PrefixCache,
        brain_url: &str,
        auth: AuthConfig,
        store: ControlPlaneStore,
    ) -> Arc<Self> {
        if store.is_enabled() {
            auth.hydrate_persisted_keys(store.load_virtual_keys());
        }
        Self::new_for_test_internal(
            policy,
            cache,
            brain_url,
            false,
            auth,
            store,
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
        Self::new_for_test_internal(
            policy,
            cache,
            brain_url,
            allow_test_hooks,
            auth,
            ControlPlaneStore::disabled(),
            max_body_bytes,
            max_concurrent_requests,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_for_test_internal(
        policy: RoutingPolicy,
        cache: PrefixCache,
        brain_url: &str,
        allow_test_hooks: bool,
        auth: AuthConfig,
        store: ControlPlaneStore,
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
            otel: OtelSpanExporter::disabled(),
            distributed_sync: DistributedStateSync::disabled(),
            store,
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

pub(crate) struct InflightGuard {
    metrics: Arc<LoomMetrics>,
    _task_guard: ActiveTaskGuard,
    _concurrency_permit: tokio::sync::OwnedSemaphorePermit,
}

impl InflightGuard {
    pub(crate) fn new(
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
pub(crate) fn extract_or_mint_traceparent(headers: &HeaderMap) -> String {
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

pub(crate) struct LoomHeaders<'a> {
    pub(crate) cache_status: &'a str,
    pub(crate) tier: &'a str,
    pub(crate) decision_source: &'a str,
    pub(crate) latency_ms: f64,
    pub(crate) cost_saved_usd: f64,
    pub(crate) actual_cost_usd: f64,
    pub(crate) decision_cost_usd: f64,
    pub(crate) cost_status: &'a str,
    pub(crate) request_id: &'a str,
    pub(crate) budget_action: Option<&'a str>,
}

pub(crate) fn attach_loom_headers(headers: &mut HeaderMap, h: LoomHeaders<'_>) {
    attach_loom_headers_with_privacy(headers, h, false, None, None, None);
}

pub(crate) fn attach_loom_headers_with_privacy(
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

pub(crate) fn openai_error_response(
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

pub(crate) fn is_truthy_header(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
        .unwrap_or(false)
}

pub(crate) fn build_candidate_chain(policy: &RoutingPolicy, primary: &str) -> Vec<String> {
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

pub(crate) fn flush_failover_hops(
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
