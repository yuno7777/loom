use dashmap::DashSet;
use prometheus::{
    Counter, CounterVec, Encoder, GaugeVec, Histogram, HistogramOpts, IntCounter, IntGauge, Opts,
    Registry, TextEncoder,
};

/// Bounds high-cardinality Prometheus label values (`tenant_id`, etc.) to prevent series OOMs (`LOOM-V4-005`).
pub struct CardinalityGuard {
    seen: DashSet<String>,
    max_unique: usize,
}

impl CardinalityGuard {
    pub fn new(max_unique: usize) -> Self {
        Self {
            seen: DashSet::new(),
            max_unique: max_unique.max(1),
        }
    }

    pub fn normalize<'a>(&self, label: &'a str) -> (&'a str, bool) {
        if self.seen.contains(label) {
            return (label, false);
        }
        if self.seen.len() < self.max_unique {
            self.seen.insert(label.to_string());
            return (label, false);
        }
        ("__overflow__", true)
    }
}

pub struct LoomMetrics {
    pub registry: Registry,
    pub requests_total: CounterVec,
    pub tenant_requests_total: CounterVec,
    pub metric_cardinality_overflow_total: IntCounter,
    pub tenant_cardinality: CardinalityGuard,
    pub proxy_overhead_ms: Histogram,
    pub decision_latency_ms: Histogram,
    pub cache_hits_total: IntCounter,
    pub cache_misses_total: IntCounter,
    pub prefix_cache_hits_total: IntCounter,
    pub cache_errors_total: IntCounter,
    pub failover_total: CounterVec,
    pub circuit_breaker_state: GaugeVec,
    pub stale_requests_cancelled_total: IntCounter,
    pub cost_saved_usd_total: Counter,
    pub inflight_requests: IntGauge,
    pub stream_errors_total: IntCounter,
    pub provider_auth_errors_total: CounterVec,
    pub requests_rejected_total: CounterVec,
    pub slow_consumer_aborts_total: IntCounter,
    pub retry_budget_exhausted_total: IntCounter,
    pub upstream_timeouts_total: CounterVec,
    pub actual_spend_usd_total: Counter,
    pub retry_wasted_usd_total: Counter,
    pub decision_plane_cost_usd_total: Counter,
    pub net_cost_saved_usd_total: Counter,
    pub cancellation_avoided_usd_total: Counter,
    pub budget_actions_total: CounterVec,
    pub capability_rejections_total: IntCounter,
    pub l1_cache_hits_total: IntCounter,
    pub singleflight_coalesced_total: IntCounter,
    pub kv_affinity_hits_total: IntCounter,
    pub provider_prompt_cache_injected_total: IntCounter,
    pub egress_redactions_total: IntCounter,
    pub indirect_tool_injections_total: IntCounter,
    pub config_reloads_total: IntCounter,
    pub hedged_requests_total: IntCounter,
    pub hedged_wins_total: IntCounter,
    pub speculative_draft_accepted_total: IntCounter,
    pub speculative_escalated_total: IntCounter,
}

impl LoomMetrics {
    pub fn new() -> Self {
        let registry = Registry::new();

        let requests_total = CounterVec::new(
            Opts::new(
                "loom_requests_total",
                "Total chat completion requests handled by Loom",
            ),
            &["tier", "decision_source", "cache_status", "status_code"],
        )
        .expect("requests_total metric");

        let proxy_overhead_ms = Histogram::with_opts(
            HistogramOpts::new(
                "loom_proxy_overhead_ms",
                "Loom proxy overhead latency excluding upstream LLM execution (ms)",
            )
            .buckets(vec![
                0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0,
                5000.0,
            ]),
        )
        .expect("proxy_overhead_ms metric");

        let decision_latency_ms = Histogram::with_opts(
            HistogramOpts::new(
                "loom_decision_latency_ms",
                "Control-plane decision cascade latency in milliseconds",
            )
            .buckets(vec![
                0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0,
                5000.0,
            ]),
        )
        .expect("decision_latency_ms metric");

        let cache_hits_total = IntCounter::new(
            "loom_cache_hits_total",
            "Total full-response Redis cache hits",
        )
        .expect("cache_hits_total");

        let cache_misses_total = IntCounter::new(
            "loom_cache_misses_total",
            "Total full-response Redis cache misses",
        )
        .expect("cache_misses_total");

        let prefix_cache_hits_total = IntCounter::new(
            "loom_prefix_cache_hits_total",
            "Total multi-turn prefix cache hits observed via blake3 prefix keys",
        )
        .expect("prefix_cache_hits_total");

        let cache_errors_total = IntCounter::new(
            "loom_cache_errors_total",
            "Total Redis cache errors handled via fail-open degradation",
        )
        .expect("cache_errors_total");

        let failover_total = CounterVec::new(
            Opts::new(
                "loom_failover_total",
                "Total automatic tier failover events",
            ),
            &["from_tier", "to_tier", "reason"],
        )
        .expect("failover_total");

        let circuit_breaker_state = GaugeVec::new(
            Opts::new(
                "loom_circuit_breaker_state",
                "Per-tier circuit breaker state (0=closed, 1=open, 2=half_open)",
            ),
            &["tier"],
        )
        .expect("circuit_breaker_state");

        let stale_requests_cancelled_total = IntCounter::new(
            "loom_stale_requests_cancelled_total",
            "Total stale in-flight requests cancelled when superseded by a newer request",
        )
        .expect("stale_requests_cancelled_total");

        let cost_saved_usd_total = Counter::new(
            "loom_cost_saved_usd_total",
            "Cumulative estimated USD saved relative to frontier_reasoning baseline",
        )
        .expect("cost_saved_usd_total");

        let inflight_requests = IntGauge::new(
            "loom_inflight_requests",
            "Current number of in-flight proxy requests (including active SSE streams)",
        )
        .expect("inflight_requests");

        let stream_errors_total = IntCounter::new(
            "loom_stream_errors_total",
            "Total mid-stream SSE upstream errors observed after headers committed",
        )
        .expect("stream_errors_total");

        let provider_auth_errors_total = CounterVec::new(
            Opts::new(
                "loom_provider_auth_errors_total",
                "Total upstream 401/403 authentication or authorization errors",
            ),
            &["tier", "status_code"],
        )
        .expect("provider_auth_errors_total");

        let requests_rejected_total = CounterVec::new(
            Opts::new(
                "loom_requests_rejected_total",
                "Total requests shed by admission control or overload protection",
            ),
            &["reason"],
        )
        .expect("requests_rejected_total");

        let slow_consumer_aborts_total = IntCounter::new(
            "loom_slow_consumer_aborts_total",
            "Total SSE streams aborted due to slow client writes exceeding write timeout",
        )
        .expect("slow_consumer_aborts_total");

        let retry_budget_exhausted_total = IntCounter::new(
            "loom_retry_budget_exhausted_total",
            "Total failover attempts suppressed because sliding-window retry budget was exhausted",
        )
        .expect("retry_budget_exhausted_total");

        let upstream_timeouts_total = CounterVec::new(
            Opts::new(
                "loom_upstream_timeouts_total",
                "Total upstream timeouts by tier and phase (ttft, stream_idle, total_deadline, body_read)",
            ),
            &["tier", "phase"],
        )
        .expect("upstream_timeouts_total");

        let actual_spend_usd_total = Counter::new(
            "loom_actual_spend_usd_total",
            "Measured actual upstream inference spend in USD (including cached/reasoning tokens)",
        )
        .expect("actual_spend_usd_total");

        let retry_wasted_usd_total = Counter::new(
            "loom_retry_wasted_usd_total",
            "Estimated USD spent on failed/retried upstream attempts",
        )
        .expect("retry_wasted_usd_total");

        let decision_plane_cost_usd_total = Counter::new(
            "loom_decision_plane_cost_usd_total",
            "Decision-plane routing expenditure in USD (Gemini API + amortized local compute)",
        )
        .expect("decision_plane_cost_usd_total");

        let net_cost_saved_usd_total = Counter::new(
            "loom_net_cost_saved_usd_total",
            "Net counterfactual USD saved after subtracting actual upstream, retry, and router costs",
        )
        .expect("net_cost_saved_usd_total");

        let cancellation_avoided_usd_total = Counter::new(
            "loom_cancellation_avoided_usd_total",
            "Estimated USD saved by cancelling superseded in-flight requests",
        )
        .expect("cancellation_avoided_usd_total");

        let budget_actions_total = CounterVec::new(
            Opts::new(
                "loom_budget_actions_total",
                "Per-tenant budget enforcement actions (downgraded, hard_capped)",
            ),
            &["action"],
        )
        .expect("budget_actions_total");

        let capability_rejections_total = IntCounter::new(
            "loom_capability_rejections_total",
            "Requests rejected with HTTP 422 because no configured tier met hard capability/context requirements",
        )
        .expect("capability_rejections_total");

        let l1_cache_hits_total = IntCounter::new(
            "loom_l1_cache_hits_total",
            "Total in-process L1 TinyLFU cache hits (0 Redis RTT)",
        )
        .expect("l1_cache_hits_total");

        let singleflight_coalesced_total = IntCounter::new(
            "loom_singleflight_coalesced_total",
            "Total concurrent duplicate requests coalesced via single-flight leader execution",
        )
        .expect("singleflight_coalesced_total");

        let kv_affinity_hits_total = IntCounter::new(
            "loom_kv_affinity_hits_total",
            "Total upstream requests routed via KV-cache consistent-hash or sticky prefix affinity",
        )
        .expect("kv_affinity_hits_total");

        let provider_prompt_cache_injected_total = IntCounter::new(
            "loom_provider_prompt_cache_injected_total",
            "Total upstream requests augmented with provider-native prompt caching directives",
        )
        .expect("provider_prompt_cache_injected_total");

        let egress_redactions_total = IntCounter::new(
            "loom_egress_redactions_total",
            "Total secrets or PII spans redacted from outbound inference responses",
        )
        .expect("egress_redactions_total");

        let indirect_tool_injections_total = IntCounter::new(
            "loom_indirect_tool_injections_total",
            "Total indirect prompt-injection attempts detected inside role=tool outputs",
        )
        .expect("indirect_tool_injections_total");

        let config_reloads_total = IntCounter::new(
            "loom_config_reloads_total",
            "Total successful atomic hot configuration reloads via ArcSwap",
        )
        .expect("config_reloads_total");

        let hedged_requests_total = IntCounter::new(
            "loom_hedged_requests_total",
            "Total speculative hedged secondary upstream requests issued",
        )
        .expect("hedged_requests_total");

        let hedged_wins_total = IntCounter::new(
            "loom_hedged_wins_total",
            "Total hedged secondary requests that beat the primary replica",
        )
        .expect("hedged_wins_total");

        registry.register(Box::new(requests_total.clone())).unwrap();
        registry
            .register(Box::new(proxy_overhead_ms.clone()))
            .unwrap();
        registry
            .register(Box::new(decision_latency_ms.clone()))
            .unwrap();
        registry
            .register(Box::new(cache_hits_total.clone()))
            .unwrap();
        registry
            .register(Box::new(cache_misses_total.clone()))
            .unwrap();
        registry
            .register(Box::new(prefix_cache_hits_total.clone()))
            .unwrap();
        registry
            .register(Box::new(cache_errors_total.clone()))
            .unwrap();
        registry.register(Box::new(failover_total.clone())).unwrap();
        registry
            .register(Box::new(circuit_breaker_state.clone()))
            .unwrap();
        registry
            .register(Box::new(stale_requests_cancelled_total.clone()))
            .unwrap();
        registry
            .register(Box::new(cost_saved_usd_total.clone()))
            .unwrap();
        registry
            .register(Box::new(inflight_requests.clone()))
            .unwrap();
        registry
            .register(Box::new(stream_errors_total.clone()))
            .unwrap();
        registry
            .register(Box::new(provider_auth_errors_total.clone()))
            .unwrap();
        registry
            .register(Box::new(requests_rejected_total.clone()))
            .unwrap();
        registry
            .register(Box::new(slow_consumer_aborts_total.clone()))
            .unwrap();
        registry
            .register(Box::new(retry_budget_exhausted_total.clone()))
            .unwrap();
        registry
            .register(Box::new(upstream_timeouts_total.clone()))
            .unwrap();
        registry
            .register(Box::new(actual_spend_usd_total.clone()))
            .unwrap();
        registry
            .register(Box::new(retry_wasted_usd_total.clone()))
            .unwrap();
        registry
            .register(Box::new(decision_plane_cost_usd_total.clone()))
            .unwrap();
        registry
            .register(Box::new(net_cost_saved_usd_total.clone()))
            .unwrap();
        registry
            .register(Box::new(cancellation_avoided_usd_total.clone()))
            .unwrap();
        registry
            .register(Box::new(budget_actions_total.clone()))
            .unwrap();
        registry
            .register(Box::new(capability_rejections_total.clone()))
            .unwrap();
        registry
            .register(Box::new(l1_cache_hits_total.clone()))
            .unwrap();
        registry
            .register(Box::new(singleflight_coalesced_total.clone()))
            .unwrap();
        registry
            .register(Box::new(kv_affinity_hits_total.clone()))
            .unwrap();
        registry
            .register(Box::new(provider_prompt_cache_injected_total.clone()))
            .unwrap();
        registry
            .register(Box::new(egress_redactions_total.clone()))
            .unwrap();
        registry
            .register(Box::new(indirect_tool_injections_total.clone()))
            .unwrap();
        registry
            .register(Box::new(config_reloads_total.clone()))
            .unwrap();
        registry
            .register(Box::new(hedged_requests_total.clone()))
            .unwrap();
        let tenant_requests_total = CounterVec::new(
            Opts::new(
                "loom_tenant_requests_total",
                "Cardinality-bounded per-tenant request count by tier",
            ),
            &["tenant", "tier"],
        )
        .expect("tenant_requests_total");

        let metric_cardinality_overflow_total = IntCounter::new(
            "loom_metric_cardinality_overflow_total",
            "Total high-cardinality label values collapsed into __overflow__",
        )
        .expect("metric_cardinality_overflow_total");

        let speculative_draft_accepted_total = IntCounter::new(
            "loom_speculative_draft_accepted_total",
            "Total speculative cascade requests served directly from verified small-model draft",
        )
        .expect("speculative_draft_accepted_total");

        let speculative_escalated_total = IntCounter::new(
            "loom_speculative_escalated_total",
            "Total speculative cascade requests escalated from draft to frontier model",
        )
        .expect("speculative_escalated_total");

        let max_tenant_cardinality = std::env::var("LOOM_METRICS_MAX_TENANTS")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(64);

        registry
            .register(Box::new(hedged_wins_total.clone()))
            .unwrap();
        registry
            .register(Box::new(tenant_requests_total.clone()))
            .unwrap();
        registry
            .register(Box::new(metric_cardinality_overflow_total.clone()))
            .unwrap();
        registry
            .register(Box::new(speculative_draft_accepted_total.clone()))
            .unwrap();
        registry
            .register(Box::new(speculative_escalated_total.clone()))
            .unwrap();

        Self {
            registry,
            requests_total,
            tenant_requests_total,
            metric_cardinality_overflow_total,
            tenant_cardinality: CardinalityGuard::new(max_tenant_cardinality),
            proxy_overhead_ms,
            decision_latency_ms,
            cache_hits_total,
            cache_misses_total,
            prefix_cache_hits_total,
            cache_errors_total,
            failover_total,
            circuit_breaker_state,
            stale_requests_cancelled_total,
            cost_saved_usd_total,
            inflight_requests,
            stream_errors_total,
            provider_auth_errors_total,
            requests_rejected_total,
            slow_consumer_aborts_total,
            retry_budget_exhausted_total,
            upstream_timeouts_total,
            actual_spend_usd_total,
            retry_wasted_usd_total,
            decision_plane_cost_usd_total,
            net_cost_saved_usd_total,
            cancellation_avoided_usd_total,
            budget_actions_total,
            capability_rejections_total,
            l1_cache_hits_total,
            singleflight_coalesced_total,
            kv_affinity_hits_total,
            provider_prompt_cache_injected_total,
            egress_redactions_total,
            indirect_tool_injections_total,
            config_reloads_total,
            hedged_requests_total,
            hedged_wins_total,
            speculative_draft_accepted_total,
            speculative_escalated_total,
        }
    }

    pub fn record_tenant_request(&self, tenant_id: &str, tier: &str) {
        let (safe_tenant, overflowed) = self.tenant_cardinality.normalize(tenant_id);
        if overflowed {
            self.metric_cardinality_overflow_total.inc();
        }
        self.tenant_requests_total
            .with_label_values(&[safe_tenant, tier])
            .inc();
    }

    pub fn render_prometheus(&self) -> String {
        let encoder = TextEncoder::new();
        let metric_families = self.registry.gather();
        let mut buf = Vec::new();
        if encoder.encode(&metric_families, &mut buf).is_ok() {
            String::from_utf8(buf).unwrap_or_default()
        } else {
            String::new()
        }
    }
}

impl Default for LoomMetrics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cardinality_guard_bounds_unbounded_tenants_to_overflow() {
        let guard = CardinalityGuard::new(3);
        assert_eq!(guard.normalize("t1"), ("t1", false));
        assert_eq!(guard.normalize("t2"), ("t2", false));
        assert_eq!(guard.normalize("t3"), ("t3", false));
        assert_eq!(guard.normalize("t1"), ("t1", false));
        assert_eq!(guard.normalize("t4"), ("__overflow__", true));
        assert_eq!(guard.normalize("t5"), ("__overflow__", true));
    }
}
