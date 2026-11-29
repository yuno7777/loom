# ADR-005: Deterministic Mock-Upstream Chaos Testing

## Status
Accepted

## Context
Validating multi-million-request throughput, SSE token streaming, and 50% fault-injection failover against live commercial LLM APIs would cost thousands of dollars, trigger account rate limits, and produce non-reproducible latency variance.

## Decision
Build `rust/mock-upstream`, a compiled Rust Axum service driven by `configs/chaos_profile.yaml` (`normal`, `load_bench`, `chaos_failover`) with hot-swappable profiles (`POST /admin/profile`), seeded PRNG fault injection (`seed: 42`), OpenAI-compatible JSON and SSE token streaming, and per-request fault headers (`X-Mock-Force-Status: 429|502`).

## Consequences
- **Positive:** Enables reproducible 2,000,000-request `oha` stress tests and 50,000-request chaos-failover tests at **\$0.00** API cost, both locally and in CI.
- **Positive:** Separates proxy overhead measurement (`load_bench` with `0 ms` sleep) from realistic TTFT/ITL streaming verification (`normal`).
- **Trade-off:** `mock-upstream` generates synthetic responses rather than real LLM completions, so routing quality must be evaluated separately via `loom_eval` on curated labeled datasets.

## Alternatives Considered
- **Wiremock / Python mock server:** Too slow for 20k+ RPS multi-million-request benchmarks and cannot run as a standalone lightweight Docker container alongside Prometheus/Grafana.
- **Live provider sandboxes:** Non-deterministic, rate-limited, and violates the Zero-Key Offline Guarantee.
