# Loom Target Architecture (Production-Grade Research Inference Gateway)

**Design Principle:** Evolve Loom into a genuinely competitive, production-grade, research-oriented LLM inference gateway **without unnecessary microservices, bloat, or mandatory Kubernetes/GPU/paid dependencies**. Preserve Loom's core identity: a lightweight, ultra-low-overhead Rust data plane paired with intelligent, empirically grounded multi-model routing and zero-key offline ergonomics.

---

## 1. High-Level Target Topology

```mermaid
flowchart TB
    subgraph Clients["Clients & SDKs"]
        OAI["OpenAI / Anthropic SDKs"]
        SDK["loom-sdk (Lightweight PyPI)"]
        UI["Astryx Ops Console (Static / Nginx)"]
    end

    subgraph DataPlane["loom-proxy (Rust / Axum / Tokio — Hot Path)"]
        Auth["AuthN / Virtual Keys / Tenant Rate & Budget Limiter"]
        Ing["Ingress Admission Control + Schema Preserver (Chat/Models/Embeddings/Responses)"]
        SecPre["Fast Edge Guard (Untrusted Roles Only + Policy Epoch)"]
        L1["L1 TinyLFU Cache (moka) + Single-Flight Coalescer"]
        Stage01["Stage 0 Structural Rules + Optional In-Process ONNX Stage 1 (<5ms)"]
        CB["Lock-Free Atomic Circuit Breakers + Retry Budget + Health/EWMA Load Balancer"]
        Adapt["Provider Adapters (OpenAI-Compat, Anthropic, Gemini, vLLM/SGLang/Ollama)"]
        Stream["SSE Frame Validator + Usage Extractor + Immediate Disconnect Propagator"]
        Attr["Measured Billing Ledger + OTel GenAI Tracing + Prometheus /metrics"]
    end

    subgraph SharedState["Optional Shared State"]
        Redis["Redis 7 / Valkey (Pipelined L2 Cache, Prefix Affinity Map, Dist Rate/Cancel PubSub)"]
    end

    subgraph ControlPlane["loom_brain (Optional Python ML Service — Cold/Ambiguous & Research Path)"]
        Calib["Calibrated Ensemble / Conformal Thresholding / Contextual Bandit"]
        Guard["Multilingual Guardrail Classifier (DeBERTa/Guard) + Policy Engine"]
        T2["Tier 2 Cloud Escalation (gemini-decision-1 Fixed Multimodal Contract)"]
        Eval["Offline/Online Feedback & Shadow Router Evaluator"]
    end

    subgraph Upstreams["Inference Backends"]
        Cloud["Cloud APIs (OpenAI, Anthropic, Gemini, Groq)"]
        SelfHost["Self-Hosted Pools (vLLM, SGLang, Ollama, llama.cpp)"]
        Mock["Enhanced mock-upstream (Chaos v2 — Zero-Key Mode)"]
    end

    Clients --> Auth --> Ing --> SecPre --> L1
    L1 <--> Redis
    L1 -->|"Cache Miss"| Stage01
    Stage01 -->|"Ambiguous / Multimodal / Research Mode"| ControlPlane
    Stage01 -->|"High-Conf Fast Route"| CB
    ControlPlane --> CB
    CB --> Adapt --> Upstreams
    Upstreams --> Stream --> Attr --> Clients
    Stream -->|"Validated Complete Response"| L1
```

---

## 2. Architectural Shifts from Current to Target

### 2.1 Rust Data Plane (`rust/loom-proxy`)
- **Zero-Loss OpenAI Protocol Fidelity:** Preserve full `ChatMessage` schema (`tool_calls`, `tool_call_id`, `name`, `audio`, `refusal`, `#[serde(flatten)]`) and add `GET /v1/models`, `POST /v1/embeddings`, and later `POST /v1/responses`.
- **True Lock-Free Resilience Primitives:** Replace `DashMap::entry(tier.to_string())` with pre-allocated per-endpoint `AtomicU64` packed state machines + RAII `HalfOpenProbeGuard` + rolling error-rate windows + per-tier token-bucket retry budgets.
- **Zero-Copy Hot Path:** Eliminate deep `ChatCompletionRequest` / `messages` cloning via borrowed serialization structs and raw `Bytes` cache envelopes (no double-JSON string escaping).
- **Production Lifecycle Controls:** Graceful `SIGTERM` draining (`with_graceful_shutdown`), configurable `DefaultBodyLimit`, `Semaphore`-based admission control (`503 Retry-After`), strict connect/TTFT/total-request timeouts, and `ArcSwap<RoutingPolicy>` atomic hot reload.

### 2.2 Multi-Tier Caching & Inference Compute Reuse
- **Correctness-First Exact Response Cache:**
  - Key = `blake3(tenant_id | policy_epoch | safety_epoch | provider_model_version | stream | canonical_messages_raw | temperature | top_p | seed | max_tokens | stop | tools | tool_choice | response_format | reasoning_effort)`.
  - Default-skip response caching for stochastic calls (`temperature > 0 && seed.is_none()`), `4xx`/`5xx`, `safe_default` unscreened responses, and truncated SSE streams.
  - Preserves exact whitespace/indentation by default.
- **Two-Tier + Single-Flight Architecture:**
  - Bounded in-process L1 (`moka`) -> Single-flight coalescing (`DashMap<Key, broadcast::Sender>`) -> Pipelined Redis L2 with command timeouts and automatic background reconnect.
- **Real Prefix Computation Reuse (Replacing Metric-Only Stub):**
  - Hierarchical message-boundary prefix hashing (`system`, `system+turn1`, `system+turn1..k`).
  - **Cloud providers:** Automatic provider-native prompt caching adapters (Anthropic `cache_control` breakpoints, OpenAI `prompt_cache_key`, Gemini explicit/implicit caching) + sticky provider affinity.
  - **Self-hosted (`vLLM` / `SGLang`):** Consistent-hash / prefix-tree replica affinity routing so multi-turn conversations hit warm `PagedAttention` / `RadixAttention` GPU KV caches.

### 2.3 Fast-First Hierarchical Routing Intelligence
Instead of running a 421M-parameter ModernBERT model on CPU for every miss only to discard its output at `conf < 0.85`:
1. **Stage 0 (Rust, `<0.2 ms`):** Structural & capability gating (context window length, vision/audio/PDF attachments, tool count, explicit model pin, tenant budget downgrade, routing decision cache lookup).
2. **Stage 1 (In-Proxy ONNX INT8 or Lightweight Sidecar, `<5–10 ms` CPU):** Distilled small encoder (`<30M`–`80M` params, e.g., INT8 ModernBERT-base / MiniLM / feature-hybrid MLP calibrated via temperature scaling + conformal nonconformity scores). Handles ~70–85% of traffic at near-zero compute cost (`<$0.20 / 1M` decisions).
3. **Stage 2 (`loom_brain` GPU Laya or Fixed `gemini-decision-1`):** Invoked **only** for genuinely uncertain middle-band prompts (`15–30%`), multimodal inputs (passing real `ImageContent`/`AudioContent`/`DocumentContent`), and suspected adversarial inputs.
4. **Stage 3 (Safe Default + Explicit Security Policy):** Configurable degraded-mode policy (`fail_closed`, `quarantine_tier`, or `safe_default_no_cache`) — never caching unscreened responses.
5. **Online Adaptation (Research Track):** Shadow evaluation + contextual-bandit updater (`LinUCB` / time-decayed digital-twin model state) using implicit production signals (retries, cancellations, JSON/tool parse failures, user feedback) to adapt routing across evolving models without full retraining.

### 2.4 Real Multi-Provider & Capability-Aware Infrastructure
- Unified `ProviderAdapter` trait in Rust supporting:
  1. **OpenAI-Compatible (`openai`, `groq`, `together`, `deepseek`, `vllm`, `sglang`, `ollama`, `llama.cpp`)** — zero-translation hot path + `stream_options.include_usage`.
  2. **Anthropic Messages API (`/v1/messages`)** — message/system/tool/SSE translation + `cache_control` + `529 overloaded` normalization.
  3. **Google Gemini API** — native `generateContent` / OpenAI-compat + multimodal & context caching.
- **Capability-Constrained Failover:** Failover candidates filtered dynamically by `(supports_vision, supports_tools, supports_json_schema, context_window >= req_tokens, region_policy, rate_limit_headroom)`.

### 2.5 Security & Multi-Tenant Architecture
- **Virtual API Keys:** Bearer token auth (`loom_sk_*`) hashed via SHA-256/Argon2, mapped to `(tenant_id, role, rate_limit_rpm/tpm, budget_usd, allowed_tiers, cache_namespace)`.
- **Edge-First Safety:** Untrusted-role-only (`user`, `tool`) pre-screening (Unicode NFKC, zero-width stripping, arbitrary-length base64/hex/URL decode) + optional multilingual guard model **before** cache read/write.
- **Tenant-Scoped Cancellation:** `CancellationRegistry` keyed by `(tenant_id, session_id)` with server-generated monotonic `u64` token IDs.
- **Zero-Trust Defaults:** Explicit CORS allowlist, `LOOM_ALLOW_TEST_HOOKS=false` default, SSRF host/CIDR validator on configured upstream URLs, non-root containers, loopback-bound admin/Redis/metrics endpoints in Compose.

### 2.6 Measured Economics & Observability
- **Accurate Streaming Usage Accounting:** Parse final SSE `usage` chunks (including `cached_tokens`, `cache_creation_input_tokens`, `reasoning_tokens`) and emit distinct metrics for **actual measured spend**, **decision-plane cost**, **retry waste**, and **counterfactual savings**.
- **OpenTelemetry GenAI Tracing:** End-to-end `traceparent` propagation (`gen_ai.system`, `gen_ai.request.model`, `gen_ai.usage.*`, `loom.decision.*`) alongside bounded-cardinality Prometheus metrics and live Astryx console introspection APIs.

---

## 3. Explicit Non-Goals (Keeping Loom Disciplined)

- **No mandatory Kubernetes / service mesh:** Single-binary `loom-proxy` + optional Docker Compose remains the zero-friction path.
- **No mandatory PostgreSQL / ClickHouse for core proxying:** Core gateway runs statelessly or with Redis only; SQLite/Postgres/OTLP exporters are strictly optional plugins for enterprise audit logs.
- **No 100+ long-tail provider bloat:** Support OpenAI-compatible (which covers ~80% of cloud + local engines natively) plus high-value native adapters (Anthropic, Gemini) instead of maintaining brittle shims for 100 niche APIs.
- **No silent LLM-output mutation:** Failover is strictly pre-first-byte; once SSE bytes leave the proxy, Loom never stitches two models' outputs together.
