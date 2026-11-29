# Loom Architecture

## 1. Plane Separation

Loom is partitioned into two independently scalable planes:

1. **Data Plane (`rust/loom-proxy`, `rust/mock-upstream`):** Built with Rust, Axum 0.8, and Tokio. Handles all client connections, HTTP/SSE reverse proxying, `blake3` prefix-aware Redis caching, per-tier circuit breakers, stale request-ID cancellation, and Prometheus `/metrics` exposition with sub-millisecond overhead and a 22.29 MB peak RSS footprint at 2M requests.
2. **Control Plane (`python/loom_brain`, `python/loom_sdk`, `python/loom_eval`):** Built with Python 3.12+, FastAPI, `convaiinnovations/laya`, and `google-genai` (`>=3.2.0`). Runs the 3-tier decision cascade to select the minimum-cost inference tier and enforce prompt-injection safety without coupling ML runtimes into the hot proxy loop.

## 2. Request Lifecycle

1. **Ingress & Cancellation Registration:** `loom-proxy` receives `POST /v1/chat/completions`. It extracts or generates `X-Request-Id` and checks `X-Loom-Session-Id`. If the same session already has an in-flight request, `CancellationRegistry` immediately fires its `CancellationToken` (aborting pending `loom_brain` or upstream SSE streams) and increments `loom_stale_requests_cancelled_total`.
2. **Prefix-Aware Cache Lookup (`cache.rs`):** Messages are canonicalized (trimmed strings, lowercased roles, sorted JSON object keys) and hashed with `blake3` into:
   - `loom:cache:full:<blake3(model_override | stream_flag | canonical_messages)>`
   - `loom:cache:prefix:<blake3(canonical_messages[0..prefix_window_messages])>`
   On a full hit (unless `X-Loom-Cache-Bypass: true`), `loom-proxy` immediately returns the cached JSON or replays cached SSE chunks with `X-Loom-Cache: HIT` and `X-Loom-Decision-Source: cache`. On a miss, `loom-proxy` checks `prefix_key` to record multi-turn prefix reuse (`loom_prefix_cache_hits_total`). Redis outages fail open and increment `loom_cache_errors_total`.
3. **3-Tier Decision Cascade (`loom_brain`):**
   - **Pre-Check:** Multimodal payloads (`image_url`, `input_audio`, PDF data URIs) or suspected prompt injections bypass Tier 1 and route directly to Tier 2.
   - **Tier 1 (Local Fast Path):** `convaiinnovations/laya` (421M ModernBERT-large) runs a single zero-output-token `choice` forward pass over `["local_small", "local_medium", "frontier_reasoning"]`. If `answer_confidence >= local_confidence_threshold` (default `0.85`), it returns immediately (`laya_local`).
   - **Tier 2 (Cloud Fallback + Safety):** Invokes `gemini-decision-1` via `google-genai` (`v1beta`) `client.decisions.create(...)` evaluating `routing_tier` (`choice`) and `is_prompt_injection` (`noul`) in one prefill pass. When `GEMINI_API_KEY` is unset (or on API error), it degrades deterministically to `heuristics.py` (`heuristic_fallback`). If `blocked: true`, `loom-proxy` returns `400 Bad Request` (`type: "policy_violation"`).
   - **Tier 3 (Safe Default):** If `loom_brain` times out (`brain_timeout_ms`) or returns 5xx, `loom-proxy` immediately selects `safe_default_tier` (`local_medium`) with `X-Loom-Decision-Source: safe_default`.
4. **Circuit Breaker & Automatic Tier Failover (`circuit_breaker.rs`):** Each tier (`local_small`, `local_medium`, `frontier_reasoning`) maintains a lock-free `DashMap`-backed state machine (`Closed` -> `Open` after `failure_threshold=5` consecutive failures -> `HalfOpen` after `recovery_timeout_ms=15000` allowing `half_open_max_probes=2`). On `429`, `500`, `502`, `503`, `504`, transport error, or open circuit, `loom-proxy` walks `failover_chain` from `configs/routing_policy.yaml` within the same client request, achieving 0 dropped requests under 50% primary-tier fault injection.
5. **Streaming, Caching & Accounting:** Non-streaming JSON responses are cached in Redis and annotated with all 5 `X-Loom-*` headers. Streaming SSE responses (`stream: true`) forward chunks immediately via an async channel while collecting frames to cache asynchronously upon clean completion.

## 3. Observability Pipeline

`loom-proxy` exposes `/metrics` in Prometheus text exposition format, scraped every `5s` by Prometheus (`deploy/prometheus/prometheus.yml`) and visualized via a pre-provisioned Grafana dashboard (`deploy/grafana/provisioning/dashboards/loom_overview.json`) tracking RPS by tier, proxy overhead quantiles (p50/p95/p99), cache hit ratio, cumulative USD saved, failover rates, circuit breaker states, and stale request cancellations.
