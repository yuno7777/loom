use prometheus::{
    Counter, CounterVec, Encoder, GaugeVec, Histogram, HistogramOpts, IntCounter, IntGauge, Opts,
    Registry, TextEncoder,
};

pub struct LoomMetrics {
    pub registry: Registry,
    pub requests_total: CounterVec,
    pub proxy_overhead_ms: Histogram,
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
                "Loom proxy and routing overhead latency in milliseconds",
            )
            .buckets(vec![
                0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0,
                5000.0,
            ]),
        )
        .expect("proxy_overhead_ms metric");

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
            "Current number of in-flight proxy requests",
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

        registry.register(Box::new(requests_total.clone())).unwrap();
        registry
            .register(Box::new(proxy_overhead_ms.clone()))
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

        Self {
            registry,
            requests_total,
            proxy_overhead_ms,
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
        }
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
