# Loom Current Architecture (As-Implemented Ground Truth)

**Audit Commit SHA:** `2a69a333e0912cd8d2e6d6691bfe7683634a1984` (`main`)  
**Audit Date:** 2026-12-27  

This document captures Loom's **actual implemented architecture** verified directly from source code—distinguishing what is genuinely implemented, partially implemented, simulated, or documented-but-missing.

---

## 1. Component Topology (As Built)

```mermaid
flowchart LR
    Client["Client / loom_sdk / Vite Console"] -->|"POST /v1/chat/completions"| Proxy["loom-proxy (Rust / Axum :8080)"]
    Proxy <-->|"Unpipelined GET/EXISTS/SETEX"| Redis["Redis 7 (:6379)"]
    Proxy -->|"POST /v1/decide (no timeout on body read)"| Brain["loom_brain (FastAPI :8000)"]
    Brain -->|"Pre-screen regex (all roles)"| Heur["heuristics.py"]
    Brain -->|"Tier 1 (unbounded to_thread)"| Laya["convaiinnovations/laya (421M)"]
    Brain -->|"Tier 2 (broken schema/parser)"| Gem["gemini-decision-1 / heuristic_fallback"]
    Proxy -->|"Single HTTP client, no upstream timeout"| Mock["mock-upstream (:8081) [All 3 tiers share 1 URL]"]
    Proxy -->|"/metrics (unauthenticated)"| Prom["Prometheus (:9090)"]
    Prom --> Graf["Grafana 11 (:3000, admin/loom-admin)"]
```

---

## 2. Implementation Status Matrix

| Documented Component / Capability | Verification Status | Exact Implementation Reality & Code Evidence |
| :--- | :--- | :--- |
| **Rust Data Plane (`rust/loom-proxy`)** | **Implemented (Prototype-Grade)** | Axum 0.8 + Tokio HTTP/SSE reverse proxy (`src/proxy.rs`, `src/lib.rs`). No auth, no graceful shutdown (`main.rs:27`), `CorsLayer::permissive()` (`lib.rs:22`), no upstream timeouts (`proxy.rs:35-39`), no admission control/body limit tuning, `ChatMessage` drops `tool_calls`/`tool_call_id`/`name` (`types.rs:4-8`). |
| **Mock Upstream (`rust/mock-upstream`)** | **Implemented (Solid)** | Deterministic seeded PRNG (`StdRng`) fault injector + JSON/SSE responder driven by `configs/chaos_profile.yaml` (`src/chaos.rs`, `src/sse.rs`). Hot profile swap via unauthenticated `POST /admin/profile`. Only simulates pre-response `429`/`502` and fixed TTFT/ITL; cannot simulate mid-stream drops, malformed SSE, slow drips, or tool-call deltas. |
| **3-Tier Python Control Plane (`python/loom_brain`)** | **Partially Implemented / Defective** | FastAPI service (`app.py`, `cascade.py`). Ignores `configs/routing_policy.yaml` completely (`app.py:32`, `cascade.py:22-45`). In zero-key mode at default `0.85` threshold, `cascade` runs CPU Laya (~550–2,061 ms) then discards Laya output and falls back to `heuristic_fallback` (identical metrics to `heuristic_only` in `bench/results/eval_summary.json`). `LayaEngine.load()` blocks FastAPI lifespan before HTTP listener binds (`app.py:36-41`), making `/readyz` 503 unreachable during warmup. |
| **Laya 421M Tier 1 Engine** | **Implemented (Unoptimized / Uncalibrated)** | `laya_engine.py` loads `convaiinnovations/laya` via `laya.load()`. No concurrency semaphore or batching (`asyncio.to_thread` unbounded, `laya_engine.py:110`); concurrent requests race `self.load()` if not preloaded. 421M ModernBERT-large on CPU yields 502 ms p50 / 1,680 ms p95 / 13,063 ms p99. |
| **Gemini Decision API Tier 2 Engine** | **Broken Live Contract** | `gemini_engine.py:26` sends `"options": [...]` instead of OpenAPI-required `"criteria": {...}` (`ChoiceQuestion`), and `gemini_engine.py:153-158` never reads `NoulAnswer.noul` (always evaluates `inj_prob = 0.0` on live responses!). `_build_input` (`gemini_engine.py:127-129`) strips all images/audio/PDFs via `extract_text_from_messages`. Never tested live (`SKIPPED`). |
| **Prompt-Injection Defense** | **Simulated / Easily Bypassed** | Offline path uses 6 English regexes + base64 strings `>=36` chars (`heuristics.py:12-19, 82, 127-149`). Empirically evaded by 11/12 realistic obfuscated/multilingual payloads and triggers 5/5 false positives on benign security/defensive-system-prompt traffic because it scans `system` messages too (`heuristics.py:93-105`). Also permanently bypassed via cache hit after brain outage (`proxy.rs:248-315, 615-630`). |
| **BLAKE3 + Redis Response Cache** | **Partially Implemented (Critical Bugs)** | `cache.rs` computes `full_key` over ONLY `(model, stream, trimmed canonical messages)` — drops `temperature`, `max_tokens`, `tools`, `response_format`, `top_p`, `seed`, `tenant_id`, and policy versions. Trims indentation/whitespace inside strings (`cache.rs:17`). Caches HTTP `400`/`401`/`403` errors and truncated SSE streams (`proxy.rs:469-645`). Fails open permanently if Redis is down at startup (`cache.rs:118-125`). |
| **Prefix-Aware Caching** | **Telemetry Stub Only (Broken Even as Metric)** | `prefix_key` writes only the tier string (`"local_small"`) to Redis and runs an extra `EXISTS` RTT on cache miss (`cache.rs:196-235`). Provides **zero** inference prefill reuse, zero provider prompt caching, zero KV-cache affinity. Moreover, `prefix_window_messages: 4` (`routing_policy.yaml:12`) exceeded the 2-message Zipf prefixes in Suite B, producing **`0` prefix hits (`0.0%`)** in `bench/results/zipf_cache_bench.json:13-15`. |
| **Circuit Breakers & Failover** | **Partially Implemented (Not Lock-Free + Deadlock Bug)** | Documented as "lock-free `DashMap`", actually uses sharded `RwLock` (`parking_lot`) with exclusive write lock + heap `String` allocation on every `allow_request` (`circuit_breaker.rs:56`). **P0 deadlock:** `HalfOpen` `probes_in_flight` is permanently leaked if a probe request is cancelled or dropped (`proxy.rs:428-448`), wedging the tier forever. Only handles pre-response `429`/`5xx`; treats `4xx` as success. |
| **Session-Scoped Cancellation** | **Partially Implemented (Security Flaw)** | `cancel.rs` cancels in-flight `.send()` and SSE loops per `X-Loom-Session-Id`, but is unauthenticated (any caller can cancel any session), trusts client `X-Request-Id` in `remove_if`, ignores cancellation during `.bytes()` / `.json()` body reads (`proxy.rs:592`, `router_client.rs:77`), and does not watch `tx.closed()` on SSE client disconnects (`proxy.rs:531-559`). Process-local only. |
| **Real Inference Providers** | **Documented / Config-Stubbed Only** | All 3 tiers in `configs/routing_policy.yaml:20-38` point to `${LOOM_UPSTREAM_URL:-http://127.0.0.1:8081}/v1/chat/completions`. No provider auth headers, no Anthropic/Gemini/Ollama adapters, no capability/context enforcement, no `/v1/models` or `/v1/embeddings`. |
| **Cost Accounting & Receipts** | **Simulated / Inflated for Streaming** | Non-streaming extracts `usage.prompt_tokens`/`completion_tokens` (`proxy.rs:161-176`) against static YAML rates. Streaming fabricates `completion_est = req.max_tokens.unwrap_or(24)` (`proxy.rs:503`), inflating reported savings up to 400× when `max_tokens` is large. Ignores cached input tokens, reasoning tokens, retries, and decision-plane compute costs. |
| **Typed Python SDK (`python/loom_sdk`)** | **Implemented (Over-Coupled)** | Clean sync/async `httpx` client (`client.py`), but packaged inside `loom-control-plane` (`pyproject.toml:6-19, 34`) forcing 3+ GB of `torch`/`transformers`/`laya`/`nvidia-*` CUDA deps onto SDK callers. Lacks auth, tools/response_format params, typed Loom errors, and resilient SSE parsing. |
| **Evaluation Framework (`python/loom_eval`)** | **Implemented (Methodologically Flawed)** | Evaluates 120 synthetic prompts (`dataset.py`) with 100% lexical overlap with `heuristics.py` keywords. `under_routing_rate_pct` (`runner.py:79-82`) only counts `frontier -> local_small`, ignoring `frontier -> local_medium` and `medium -> local_small`. Measures synthetic label agreement, not downstream LLM answer quality. |
| **Operations Console (`frontend/`)** | **Implemented (Hybrid Live/Static Dev-Only)** | Clean React 19 + TypeScript + Meta Astryx Neutral UI (`App.tsx`, 4 views). `OverviewView` & `BenchmarksView` are 100% hardcoded static snapshots; `MonitoringView:85` silently falls back to fake `"71.2%"` cache hit rate when live proxy has 0 requests. SSE playground buffers full stream (`res.text()`). Dev-server proxy only (no production Docker/Nginx build, 1.62 MB unsplit bundle). |
| **Observability & Docker Compose** | **Implemented (Dev-Only Security Posture)** | Prometheus + Grafana 11 Compose stack (`deploy/docker-compose.yml`). Binds all internal ports (including unauthenticated Redis & `/admin/profile`) to `0.0.0.0`, hardcodes Grafana `admin/loom-admin` + anonymous viewer, defaults `LOOM_ALLOW_TEST_HOOKS=true`, runs all containers as `root`, pulls ~4.58 GB CUDA wheels into CPU `loom-brain` image, and lacks `uid: Prometheus` in Grafana datasource provisioning. |

---

## 3. Exact Request Execution Path (Line-by-Line)

1. **Ingress (`rust/loom-proxy/src/proxy.rs:217-246`)**:
   - Axum deserializes `Json<ChatCompletionRequest>` (`types.rs:11-23`). Unknown top-level keys go into `extra`, **but** `ChatMessage` (`types.rs:5-8`) has only `role` and `content` (silently dropping `tool_calls`, `tool_call_id`, `name`).
   - Increments `loom_inflight_requests` via `InflightGuard` (dropped prematurely on SSE stream spawn at line 590!).
   - Registers `(session_id, request_id)` in `CancellationRegistry`, cancelling prior in-flight request for the same `session_id` without tenant isolation.
   - Computes `blake3` `full_key` and `prefix_key` from `(req.model, req.stream, canonicalize_messages(&req.messages))`.
2. **Cache Lookup (`proxy.rs:248-315`)**:
   - Executes **before** prompt-injection check.
   - On `HIT`, replays `CachedPayload` JSON or `sse_chunks` with HTTP `200 OK` (even if the cached payload was an upstream `401` error or truncated SSE!).
   - On `MISS`, issues a second sequential Redis RTT (`EXISTS prefix_key`) solely to increment `loom_prefix_cache_hits_total`.
3. **Decision Cascade (`proxy.rs:317-376` -> `router_client.rs:49-94` -> `loom_brain/cascade.py:46-107`)**:
   - `loom-proxy` clones `req.messages` and POSTs to `loom_brain /v1/decide` with `brain_timeout_ms` (5000 ms in YAML; 1500 ms in Rust fallback default).
   - `loom_brain` runs `detect_multimodal_payload` and `detect_prompt_injection` across all message roles.
   - If multimodal or suspected injection: calls `GeminiDecisionEngine` (which strips media and has broken `ChoiceQuestion`/`NoulAnswer` schema when `GEMINI_API_KEY` is set, or falls back to `heuristics.py`).
   - Otherwise: calls `LayaEngine.predict` via unbounded `asyncio.to_thread`; if `confidence < 0.85`, discards Laya's decision and escalates to Tier 2.
   - On `loom_brain` timeout/5xx: `router_client` returns `safe_default` (`local_medium`, `blocked: false`).
4. **Upstream Failover Loop (`proxy.rs:378-658`)**:
   - Builds `candidates = [primary, ...failover_chain]`.
   - For each tier: acquires exclusive `DashMap` shard write lock in `allow_request`; clones full `ChatCompletionRequest` with rewritten `model`; forwards `X-Loom-Target-Tier`, `X-Request-Id`, and unconditionally forwards `X-Mock-Force-Status` / `X-Mock-Force-Tier` with **no HTTP timeout**.
   - Retries ONLY on transport error or HTTP `{429, 500, 502, 503, 504}`.
   - Calls `record_success` immediately on headers (before body read!).
   - For `stream: true`: spawns Tokio task forwarding `bytes_stream()` through `mpsc::channel(32)`, collecting valid UTF-8 chunks unboundedly and writing to Redis on EOF regardless of whether `[DONE]` was received.
   - For `stream: false`: awaits `bytes()` (not cancellation-wrapped), writes response (including 4xx errors and `safe_default` responses!) to Redis via two sequential `SETEX` RTTs, emits `X-Loom-*` headers, returns body.

---

## 4. Architectural Strengths Worth Preserving

1. **Clean Data-Plane / Control-Plane Split (`ADR-001`)**: Keeping Rust/Axum/Tokio on the hot network/streaming path and isolating Python ML/experimentation behind a bounded HTTP contract with fail-open degradation is fundamentally sound (and can later host an embedded ONNX/Rust Stage 1 fast path without losing Python research agility).
2. **Zero-Key Offline Developer Experience**: Booting the full gateway, Redis, deterministic chaos upstream, Prometheus, Grafana, and Astryx console with zero API keys or GPU requirements is a rare ergonomic strength that must remain first-class.
3. **Transparent `X-Loom-*` Receipt Headers**: Surfacing cache status, resolved tier, decision source, proxy overhead, and cost delta on every HTTP response provides strong developer ergonomics and auditability.
4. **Deterministic Compiled Chaos Simulator (`rust/mock-upstream`)**: Having a zero-cost, seeded Rust upstream simulator lays a strong foundation for deterministic failure testing once expanded to streaming and multi-tier fault modes.
5. **Clean Astryx Operations Console Foundation**: The React 19 + TypeScript + Meta Astryx Neutral UI passes all 25 `astryx doctor` checks and offers a clean visual language ready to wire to real live telemetry.
