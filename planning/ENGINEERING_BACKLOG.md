# Loom Comprehensive Engineering Backlog

**Audit Commit SHA:** `2a69a333e0912cd8d2e6d6691bfe7683634a1984` (`main`)  
**Total Deduplicated Tasks:** **94**  
**By Priority:** `P0`: 19 | `P1`: 38 | `P2`: 30 | `P3`: 7  
**By Classification:** Confirmed Defects: 38 | Proposed Features: 49 | Research Hypotheses: 7  
**Machine-Readable Source of Truth:** `planning/TASK_REGISTRY.json`

---

## Summary Table by Category

| Category | Total | P0 | P1 | P2 | P3 | Defects | Features | Research |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `LOOM-RUST` | 15 | 4 | 7 | 4 | 0 | 11 | 4 | 0 |
| `LOOM-SEC` | 12 | 6 | 3 | 3 | 0 | 7 | 5 | 0 |
| `LOOM-CACHE` | 10 | 2 | 3 | 4 | 1 | 3 | 6 | 1 |
| `LOOM-REL` | 7 | 2 | 4 | 0 | 1 | 5 | 1 | 1 |
| `LOOM-PROVIDER` | 9 | 0 | 4 | 5 | 0 | 0 | 9 | 0 |
| `LOOM-ML` | 10 | 2 | 5 | 3 | 0 | 3 | 7 | 0 |
| `LOOM-COST` | 5 | 1 | 2 | 2 | 0 | 1 | 4 | 0 |
| `LOOM-EVAL` | 6 | 1 | 4 | 1 | 0 | 2 | 4 | 0 |
| `LOOM-UI` | 5 | 0 | 2 | 3 | 0 | 2 | 3 | 0 |
| `LOOM-SDK` | 3 | 0 | 2 | 1 | 0 | 1 | 2 | 0 |
| `LOOM-INFRA` | 5 | 0 | 2 | 3 | 0 | 2 | 3 | 0 |
| `LOOM-OSS` | 2 | 1 | 0 | 1 | 0 | 1 | 1 | 0 |
| `LOOM-RES` | 5 | 0 | 0 | 0 | 5 | 0 | 0 | 5 |

---

## LOOM-RUST (15 Tasks)

### LOOM-RUST-001: Preserve full OpenAI ChatMessage schema (tool_calls, tool_call_id, name, optional content)
- **Category:** `LOOM-RUST` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** ChatMessage in loom-proxy only defines role and non-optional content: Value, silently stripping tool_calls, tool_call_id, name, refusal, and audio on deserialization and rejecting OpenAI assistant messages where content is omitted.
- **Evidence:** `rust/loom-proxy/src/types.rs:4-8`; `Live probe_1_tool_calls_stripped: assistant_has_tool_calls_after_proxy=false, tool_msg_has_tool_call_id_after_proxy=false, tool_msg_has_name_after_proxy=false`
- **Proposed Technical Solution:** Change ChatMessage to use #[serde(default)] content: Value plus #[serde(flatten)] extra: serde_json::Map<String, Value> (or explicit typed Option fields for name, tool_call_id, tool_calls + flatten extra), ensuring byte-faithful passthrough to upstream and inclusion in cache hashing and token estimation.
- **Alternatives Considered:** Passthrough raw JSON bytes without deserializing messages (harder to inspect multimodal/cache keys cleanly); Enumerate all OpenAI fields without flatten (breaks on future provider extensions such as reasoning_content or cache_control)
- **Expected Impact:** Unblocks all agentic, function-calling, and multi-turn tool-use OpenAI-compatible applications.
- **Risks & Trade-offs:** Slightly larger deserialized ChatMessage struct in memory; must ensure extra keys are deterministically ordered when hashed.
- **Measurable Acceptance Criteria:**
  - Assistant messages with content: null or omitted content and tool_calls deserialize with HTTP 200 and forward tool_calls verbatim.
  - Tool messages preserve tool_call_id and name verbatim to upstream.
  - probe_1_tool_calls_stripped reports true for all 3 preserved fields.
- **Required Regression Tests / Benchmarks:** Unit test in types.rs for omitted content + tool_calls; wiremock integration test verifying exact upstream JSON equality.
- **Definition of Done:** PR merged with unit + wiremock integration tests passing in cargo test and clippy clean.

### LOOM-RUST-002: Fix non-2xx upstream status handling (prevent 4xx caching, bogus record_success, and SSE 200 override)
- **Category:** `LOOM-RUST` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** proxy.rs only treats 429/500/502/503/504 as failures; 400/401/403/404/422 responses trigger circuit_breakers.record_success(), get written to Redis, are counted as status_code="200" in Prometheus, replay as HTTP 200 on cache HIT, and force HTTP 200 + text/event-stream when stream=true.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:468-488, 514, 574-580, 615-645`; `Live probe_3_401_cached_and_replayed_as_200: first_call_status=401, second_call_status=200, second_call_cache_header=HIT, body contains Invalid API key`
- **Proposed Technical Solution:** Explicitly branch on status.is_success(): for non-retriable 4xx (400, 404, 422), forward exact status/content-type/body without caching and without mutating circuit-breaker success; for auth/quota errors (401, 403), emit provider_auth_error metric, optionally fail over if configured for misconfigured-tier isolation, and never cache; record actual status.as_u16().to_string() in loom_requests_total.
- **Alternatives Considered:** Retry all 4xx on failover chain (bad for deterministic 400 user schema errors—wastes latency and triggers false failovers); Cache 4xx negative responses briefly (dangerous for transient 401/403 key rotation and leaks error bodies across tenants)
- **Expected Impact:** Eliminates severe error cache poisoning, bogus HTTP 200 error replays, and corrupted SLI error metrics.
- **Risks & Trade-offs:** Must classify 401/403 carefully: bad provider key should alert and optionally fail over, whereas 400 invalid user payload should fail fast.
- **Measurable Acceptance Criteria:**
  - Upstream 400/401/403/404/422 is never written to Redis (cache_misses increments, subsequent call hits upstream).
  - Streaming request receiving upstream 401 returns HTTP 401 JSON (never 200 text/event-stream).
  - loom_requests_total records exact upstream status_code label (e.g. "401").
  - record_success is only invoked on 2xx completions.
- **Required Regression Tests / Benchmarks:** wiremock integration tests for JSON and stream=true receiving 400, 401, 403, 422; verify Redis remains empty and Prometheus labels match.
- **Definition of Done:** All non-2xx JSON and streaming paths covered by integration tests; probe_3 passes negatively.

### LOOM-RUST-003: Eliminate HalfOpen circuit-breaker probe counter leak and permanent tier deadlock via RAII guard
- **Category:** `LOOM-RUST` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** allow_request() increments probes_in_flight when entering HalfOpen, but if the upstream request is cancelled (499), client drops TCP, or task panics before record_success/record_failure, probes_in_flight is never decremented and the tier remains permanently wedged in HalfOpen with no timeout.
- **Evidence:** `rust/loom-proxy/src/circuit_breaker.rs:65-83`; `rust/loom-proxy/src/proxy.rs:393-488 (early return at 428-448 skips record_success/record_failure)`
- **Proposed Technical Solution:** Return a typed ProbePermit / RAII guard from allow_request() whose Drop implementation decrements probes_in_flight (or releases the half-open slot) if neither record_success() nor record_failure() consumed the permit, plus enforce a half_open_timeout_ms safety ceiling.
- **Alternatives Considered:** Manual cleanup on every return path in proxy.rs (fragile under future edits, early returns, or Tokio task drops on client disconnect)
- **Expected Impact:** Prevents permanent outage of a recovered inference tier after transient cancellations during HalfOpen probing.
- **Risks & Trade-offs:** Negligible overhead (one drop flag check); requires clear separation between transport/provider failure vs. client-initiated cancellation (cancellations release the probe without penalizing provider health).
- **Measurable Acceptance Criteria:**
  - Cancelling half_open_max_probes concurrent requests during HalfOpen releases all probe slots upon drop.
  - Subsequent probe requests are admitted and can cleanly close the circuit breaker.
- **Required Regression Tests / Benchmarks:** Unit test in circuit_breaker.rs dropping ProbePermit without recording outcome; integration test cancelling a HalfOpen probe via X-Loom-Session-Id then verifying recovery.
- **Definition of Done:** RAII permit implemented and verified against drop/cancellation/panic scenarios.

### LOOM-RUST-004: Fix multi-byte UTF-8 corruption in routing_policy.yaml env var expander
- **Category:** `LOOM-RUST` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M0` | **Complexity:** `XS` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** expand_env_vars iterates raw bytes and executes out.push(bytes[i] as char), corrupting any non-ASCII UTF-8 characters (e.g. YAML comments, tenant names, descriptions) into Latin-1 mojibake.
- **Evidence:** `rust/loom-proxy/src/config.rs:147-172 (specifically line 168: out.push(bytes[i] as char))`
- **Proposed Technical Solution:** Iterate over &str slices using find("${") and push valid UTF-8 substrings (&input[cursor..start]) instead of byte-by-byte char casting.
- **Alternatives Considered:** Add regex crate dependency (unnecessary—simple slice scanning with str::find is zero-dependency and faster).
- **Expected Impact:** Prevents silent config corruption or YAML parse crashes when routing_policy.yaml contains UTF-8 characters.
- **Risks & Trade-offs:** None.
- **Measurable Acceptance Criteria:**
  - expand_env_vars preserves arbitrary UTF-8 (emoji, CJK, accented characters) identically alongside ${VAR:-default} substitutions.
- **Required Regression Tests / Benchmarks:** Unit tests in config.rs covering UTF-8 comments/values, nested/unclosed ${, and empty-env fallback.
- **Definition of Done:** Slice-based UTF-8-safe expander merged with unit tests.

### LOOM-RUST-005: Replace write-locked DashMap circuit breaker with true lock-free atomic state machine and rolling failure window
- **Category:** `LOOM-RUST` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-003`
- **Current Problem:** Documentation claims lock-free DashMap circuit breakers, but DashMap uses sharded parking_lot RwLocks and allow_request() calls self.tiers.entry(tier.to_string()), taking an exclusive write lock and heap-allocating a String on every request across only 3 fixed keys. Also uses consecutive failures rather than a failure-rate window, so an 80% failing upstream with occasional successes never opens.
- **Evidence:** `rust/loom-proxy/src/circuit_breaker.rs:33-125`; `README.md:27, docs/ARCHITECTURE.md:22, docs/decisions/ADR-004-circuit-breaker-and-tier-failover.md:10`; `Cargo build output confirming dashmap v6.2.1 compiles with parking_lot v0.12.5`
- **Proposed Technical Solution:** Pre-allocate an immutable map of TierId -> Arc<AtomicCircuitBreaker> at config load/reload time; pack (state: 2 bits, probes_in_flight: 14 bits, generation/opened_epoch_ms: 48 bits) in an AtomicU64 updated via compare_exchange loops (true lock-free!) paired with an atomic ring-buffer sliding error-rate window (e.g., open if >= min_requests and error_rate >= threshold OR consecutive_failures >= threshold) and configurable half_open_success_threshold.
- **Alternatives Considered:** Read-lock fast path on DashMap::get() (still takes RwLock read lock and requires String key lookup; does not fix sliding failure-rate blind spot)
- **Expected Impact:** Eliminates shard write-lock serialization under high concurrency, removes per-request heap String allocations, and accurately trips on partial-brownout error rates.
- **Risks & Trade-offs:** Bit-packed AtomicU64 CAS transitions require careful memory ordering (AcqRel/Acquire) and loom/proptest concurrency verification.
- **Measurable Acceptance Criteria:**
  - allow_request executes zero heap allocations and zero mutex/rwlock acquisitions in steady-state Closed mode.
  - Breaker trips cleanly on sustained 50% error rate even when errors are interleaved with successes.
  - Passes multi-threaded contention stress test (64 threads x 100k transitions) with zero leaked probes or invalid state transitions.
- **Required Regression Tests / Benchmarks:** Multi-threaded unit stress test; micro-benchmark comparing old DashMap vs atomic breaker under 64-thread contention.
- **Definition of Done:** Lock-free atomic breaker merged, documented accurately in ADR-004, and contention-verified.

### LOOM-RUST-006: Enforce upstream HTTP connect, TTFT/read, and end-to-end request timeouts plus HTTP pool tuning
- **Category:** `LOOM-RUST` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-003`
- **Current Problem:** reqwest::Client in proxy.rs configures no connect_timeout, no read_timeout, no total upstream request timeout, no pool_idle_timeout, and no TCP keepalive. A stalled/blackholed upstream holds sockets, Tokio tasks, and inflight slots indefinitely.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:35-39, 412-450`; `rust/loom-proxy/src/config.rs:124 vs configs/routing_policy.yaml:4 (inconsistent brain_timeout_ms default 1500 vs 5000)`
- **Proposed Technical Solution:** Add configurable per-tier connect_timeout_ms, ttft_timeout_ms (headers/first chunk), stream_idle_timeout_ms (max gap between SSE chunks), total_request_timeout_ms, pool_idle_timeout_secs, and tcp_keepalive_secs; propagate remaining request deadline budget across failover hops and align Rust fallback_default with routing_policy.yaml.
- **Alternatives Considered:** Single flat reqwest::Client::timeout() (breaks long legitimate streaming completions while still being too loose for connect/TTFT stalls).
- **Expected Impact:** Prevents connection pool exhaustion and hanging client requests during provider brownouts or TCP blackholes.
- **Risks & Trade-offs:** Too-aggressive stream_idle_timeout_ms could kill slow reasoning models during long thinking pauses; must be configurable per tier (e.g., 60s for frontier_reasoning vs 15s for local_small).
- **Measurable Acceptance Criteria:**
  - Blackholed upstream times out within connect_timeout_ms/ttft_timeout_ms and triggers failover.
  - Stalled SSE stream (no bytes for stream_idle_timeout_ms) aborts cleanly and increments timeout metric.
  - Total request deadline stops failover loops once caller budget is exhausted.
- **Required Regression Tests / Benchmarks:** wiremock delayed-header and stalled-stream integration tests verifying bounded timeout and failover.
- **Definition of Done:** All timeout knobs configurable in routing_policy.yaml with safe defaults and automated integration tests.

### LOOM-RUST-007: Implement graceful shutdown draining in-flight HTTP/SSE streams on SIGTERM/SIGINT
- **Category:** `LOOM-RUST` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** axum::serve(listener, app) in both loom-proxy and mock-upstream has no with_graceful_shutdown() signal handler, immediately severing active SSE streams and dropping in-flight responses during rolling deploys or container stops.
- **Evidence:** `rust/loom-proxy/src/main.rs:27-29`; `rust/mock-upstream/src/main.rs:42-44`
- **Proposed Technical Solution:** Wire tokio::signal (SIGINT + Unix SIGTERM) into axum::serve(...).with_graceful_shutdown(shutdown_signal), flip /readyz to 503 immediately on shutdown start, drain active HTTP/SSE tasks up to LOOM_SHUTDOWN_GRACE_SECS (default 30s) via TaskTracker, and flush pending async Redis writes cleanly.
- **Alternatives Considered:** Let Kubernetes preStop sleep handle draining alone (still drops long-lived SSE streams if binary exits abruptly on SIGTERM).
- **Expected Impact:** Enables zero-downtime rolling upgrades for long-lived streaming inference traffic.
- **Risks & Trade-offs:** Requires bounded grace deadline so hung clients cannot prevent pod termination forever.
- **Measurable Acceptance Criteria:**
  - Sending SIGTERM during an active SSE stream stops accepting new connections, returns 503 on /readyz, allows the active stream to finish cleanly, and exits with code 0.
- **Required Regression Tests / Benchmarks:** Integration test spawning loom-proxy, opening a slow SSE stream, sending SIGTERM, and asserting full stream receipt and exit code 0.
- **Definition of Done:** Graceful shutdown implemented in both binaries with automated SIGTERM drain test.

### LOOM-RUST-008: Add request admission control, configurable body size limits, and overload shedding
- **Category:** `LOOM-RUST` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M1b` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** loom-proxy has no configurable DefaultBodyLimit (silently relying on Axum's 2 MB default—unconfigurable for either small-text DoS protection or legitimate multimodal image/PDF payloads) and no concurrency cap or overload shedding.
- **Evidence:** `rust/loom-proxy/src/lib.rs:17-24`; `rust/loom-proxy/src/proxy.rs:217-223`
- **Proposed Technical Solution:** Add configurable LOOM_MAX_BODY_BYTES (default 4 MB), LOOM_MAX_CONCURRENT_REQUESTS (owned Semaphore with try_acquire / short queue timeout returning HTTP 503 + Retry-After + OpenAI error JSON), and per-tier upstream concurrency semaphores.
- **Alternatives Considered:** Rely purely on external load balancer limits (cannot distinguish fast cache hits from expensive upstream/control-plane misses).
- **Expected Impact:** Protects proxy RSS and tail latency under burst overload and prevents memory-exhaustion DoS.
- **Risks & Trade-offs:** Overly low concurrency limit can cause premature 503s during slow-streaming bursts; separate ingress cap from upstream-miss concurrency cap.
- **Measurable Acceptance Criteria:**
  - Payloads exceeding LOOM_MAX_BODY_BYTES return HTTP 413 JSON cleanly.
  - Concurrency beyond configured cap returns HTTP 503 with Retry-After and increments loom_requests_rejected_total.
- **Required Regression Tests / Benchmarks:** Integration tests for 413 payload limit and 503 load shedding under synthetic burst.
- **Definition of Done:** Admission control layers implemented, documented, and tested.

### LOOM-RUST-009: Eliminate hot-path prompt cloning and double-JSON cache encoding
- **Category:** `LOOM-RUST` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-001`, `LOOM-CACHE-001`
- **Current Problem:** On every cache miss, proxy.rs:409 clones the entire ChatCompletionRequest (including all messages and extra maps) per failover attempt, router_client.rs:57 clones req.messages again, and cache.rs/types.rs double-encodes json_body as an escaped String inside a JSON-serialized CachedPayload.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:409, 616-625`; `rust/loom-proxy/src/router_client.rs:57`; `rust/loom-proxy/src/types.rs:78-83, 103-112`; `rust/loom-proxy/src/cache.rs:170, 185, 216-217`
- **Proposed Technical Solution:** Use borrowed Serialize structs (&[ChatMessage], &str model override) for both BrainDecideRequest and upstream forwarding (zero message clones), and store CachedPayload using a compact binary/length-prefixed header + raw UTF-8 response Bytes (or serde_json::value::RawValue / bincode/postcard envelope) to eliminate JSON string escaping and copying.
- **Alternatives Considered:** Keep serde_json envelope with Box<RawValue> (simpler Redis debuggability while still eliminating double escaping).
- **Expected Impact:** Cuts heap allocations and CPU serialization overhead significantly on large multi-turn and RAG prompts (4k–128k tokens).
- **Risks & Trade-offs:** Binary cache format requires version prefix in Redis key (loom:v2:...) for zero-downtime rolling upgrades.
- **Measurable Acceptance Criteria:**
  - Zero req.clone() or req.messages.clone() on the request hot path.
  - Benchmarked 16 KB prompt cache-hit p99 latency improves by >=25% and memory allocations drop measurably.
- **Required Regression Tests / Benchmarks:** Unit round-trip tests for cache envelope; benchmark comparing 16 KB prompt throughput before/after.
- **Definition of Done:** Borrowed serialization + raw-bytes cache envelope merged and benchmarked.

### LOOM-RUST-010: Fix SSE InflightGuard lifetime, 499 cancellation metrics/headers, and proxy overhead histogram buckets
- **Category:** `LOOM-RUST` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** InflightGuard drops immediately when chat_completions returns a streaming Response (so active SSE streams are invisible in loom_inflight_requests); cancelled 499 paths skip loom_requests_total and emit &tier instead of "cancelled" in X-Loom-Tier (violating API_SPECIFICATION.md:21); loom_proxy_overhead_ms buckets stop at 250 ms despite CPU Laya taking 500–2,061 ms.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:223, 324-345, 428-448, 525, 590`; `rust/loom-proxy/src/metrics.rs:39-41`; `docs/API_SPECIFICATION.md:21`
- **Proposed Technical Solution:** Move InflightGuard into the spawned SSE task so it drops only when the stream closes; emit X-Loom-Tier: cancelled and increment loom_requests_total{status_code="499"} on all cancellation paths; extend histogram buckets up to 5000.0 ms and split loom_proxy_overhead_ms from loom_decision_latency_ms.
- **Alternatives Considered:** Keep single combined histogram (hides whether latency came from Rust proxy vs. ML control plane).
- **Expected Impact:** Restores observability accuracy for concurrent streaming capacity, cancellation rates, and p95/p99 latency SLOs.
- **Risks & Trade-offs:** Updating histogram bucket boundaries changes PromQL bucket series; document in CHANGELOG.
- **Measurable Acceptance Criteria:**
  - loom_inflight_requests stays >=1 while an SSE stream is open and returns to 0 after stream EOF/cancel.
  - 499 responses set X-Loom-Tier: cancelled and increment loom_requests_total with status_code="499".
  - Separate proxy overhead vs decision latency histograms resolve up to 5,000 ms.
- **Required Regression Tests / Benchmarks:** Integration tests asserting inflight gauge during open SSE stream and 499 metric/header compliance.
- **Definition of Done:** Metrics and header invariants fixed and covered by integration tests.

### LOOM-RUST-011: Implement atomic hot configuration reload via ArcSwap
- **Category:** `LOOM-RUST` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-005`, `LOOM-SEC-003`
- **Current Problem:** ProxyState stores RoutingPolicy immutably at startup; updating tier pricing, failover chains, model endpoints, or thresholds requires restarting loom-proxy and dropping connections.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:24, 68`; `rust/loom-proxy/src/config.rs:57-62`
- **Proposed Technical Solution:** Wrap active policy + provider registry in arc_swap::ArcSwap (already in Cargo.lock via transitive deps), validate new YAML atomically via SIGHUP or authenticated POST /admin/reload, bump policy_epoch for cache key versioning, and retain old policy on validation failure.
- **Alternatives Considered:** tokio::sync::RwLock<RoutingPolicy> (contention on high RPS read path vs wait-free ArcSwap::load()).
- **Expected Impact:** Enables zero-downtime pricing updates, emergency failover-chain rerouting, and policy threshold tuning.
- **Risks & Trade-offs:** Must preserve existing circuit-breaker state for unchanged tier/endpoint IDs across reloads.
- **Measurable Acceptance Criteria:**
  - Valid reload updates routing/pricing atomically on next request without dropping active SSE streams.
  - Invalid YAML reload returns 400 and leaves previous policy active untouched.
- **Required Regression Tests / Benchmarks:** Integration test modifying policy YAML during live streaming traffic and verifying atomic cutover + rollback on bad YAML.
- **Definition of Done:** Hot reload implemented with atomic validation and rollback tests.

### LOOM-RUST-012: Audit and optimize Cargo dependencies, replace deprecated serde_yaml, and add LTO/strip release profile
- **Category:** `LOOM-RUST` | **Priority:** `P2` | **Type:** `confirmed_defect` | **Milestone:** `M6` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** Cargo emits warnings for unused thiserror (loom-proxy), unused tokio-stream (mock-upstream), unused workspace.package.authors, compiles deprecated serde_yaml v0.9.34+deprecated, enables tokio features=["full"] unnecessarily, installs libssl-dev in Dockerfiles despite using rustls, and builds unstripped 11 MB release binaries without LTO.
- **Evidence:** `Cargo.toml:12, rust/loom-proxy/Cargo.toml:9,18,21,23,27, rust/mock-upstream/Cargo.toml:10`; `rust/loom-proxy/Dockerfile:3, rust/mock-upstream/Dockerfile:3`; `cargo build --release output: loom-proxy=11M, mock-upstream=3.6M, duplicate base64/hashbrown/socket2/getrandom/thiserror`
- **Proposed Technical Solution:** Migrate serde_yaml to maintained serde_yaml_ng (or serde_yml), remove unused dependencies/fields, narrow tokio features to [rt-multi-thread, macros, net, time, sync, signal], remove unused libssl-dev from Dockerfiles, and add [profile.release] lto="thin", codegen-units=1, strip="symbols".
- **Alternatives Considered:** Keep serde_yaml 0.9 (risks unpatched unsafe-libyaml CVEs).
- **Expected Impact:** Zero Cargo manifest warnings, smaller attack surface, faster container builds, and ~35–50% smaller release binaries.
- **Risks & Trade-offs:** Slightly longer release compile time with thin LTO (~10–20s extra).
- **Measurable Acceptance Criteria:**
  - Zero warnings from cargo check/clippy/build on Rust stable.
  - serde_yaml removed from Cargo.lock; loom-proxy release binary <7 MB.
- **Required Regression Tests / Benchmarks:** cargo test --workspace, docker build verification, binary size comparison.
- **Definition of Done:** Clean Cargo manifests, Dockerfiles, and release profile passing CI.

### LOOM-RUST-013: Add optional Redis-backed distributed state sync for horizontally scaled loom-proxy replicas
- **Category:** `LOOM-RUST` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M7` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-005`, `LOOM-SEC-004`, `LOOM-CACHE-003`
- **Current Problem:** Circuit breaker health, session cancellation registry, and rate-limit buckets are process-local only; when running N loom-proxy replicas behind a load balancer, a superseding request hitting replica B fails to cancel an active stream on replica A, and each replica independently discovers upstream outages.
- **Evidence:** `rust/loom-proxy/src/cancel.rs:6-9`; `rust/loom-proxy/src/circuit_breaker.rs:33-36`; `docs/ARCHITECTURE.md:5`
- **Proposed Technical Solution:** Add opt-in Redis Pub/Sub broadcast channel for (tenant_id, session_id, token_id) cancellation signals and circuit-breaker trip advisories (local breaker remains authoritative for sub-µs hot path, while remote trip advisories accelerate detection), plus Redis Lua sliding-window rate limits.
- **Alternatives Considered:** Synchronous Redis check per request for cancellation/circuit state (adds unacceptable network latency to hot path).
- **Expected Impact:** Makes horizontal scaling of loom-proxy across multiple pods genuinely coherent.
- **Risks & Trade-offs:** Redis Pub/Sub is best-effort; must degrade cleanly to local-only mode when Redis is unavailable.
- **Measurable Acceptance Criteria:**
  - Sending a superseding X-Loom-Session-Id request to replica B cancels an active SSE stream on replica A within <25 ms.
  - Replica A opening a circuit breaker advises replica B within <50 ms.
- **Required Regression Tests / Benchmarks:** Multi-instance integration test launching two loom-proxy processes against shared Redis.
- **Definition of Done:** Optional distributed sync mode implemented, fail-open verified, and documented.

### LOOM-RUST-014: Isolate control-plane vs. per-provider HTTP connection pools with HTTP/2 ALPN and pool telemetry
- **Category:** `LOOM-RUST` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-006`, `LOOM-PROVIDER-001`
- **Current Problem:** ProxyState uses one shared reqwest::Client (proxy.rs:35-39, 50) for both localhost loom_brain and all external TLS upstreams; slow upstream TLS handshakes or pool pressure can contend with control-plane connections and prevent provider-specific HTTP/2 / TLS tuning.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:35-54`
- **Proposed Technical Solution:** Create a dedicated lightweight local HTTP client for loom_brain and per-provider reqwest::Client instances with provider-specific pool_max_idle_per_host, HTTP/2 adaptive window/keepalive, TLS session reuse, and connection pool saturation metrics.
- **Alternatives Considered:** Keep one global reqwest::Client (cannot isolate per-provider pool sizing, custom TLS CA roots, or proxy settings).
- **Expected Impact:** Eliminates cross-provider connection interference and cuts TLS/TCP handshake tail latency on cloud APIs.
- **Risks & Trade-offs:** More open idle FDs across providers; bound pool_max_idle_per_host and pool_idle_timeout per provider.
- **Measurable Acceptance Criteria:**
  - Each provider uses an isolated HTTP client with independent timeouts and pool limits.
  - Saturating one provider pool has zero measurable latency impact on loom_brain or other providers.
- **Required Regression Tests / Benchmarks:** Integration test saturating provider A while asserting healthy p99 on provider B and loom_brain.
- **Definition of Done:** Per-provider isolated HTTP pools merged and benchmarked.

### LOOM-RUST-015: Standardize OpenAI error envelopes and propagate X-Request-Id / tracing spans across all response paths
- **Category:** `LOOM-RUST` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-002`
- **Current Problem:** proxy.rs generates/extracts request_id (proxy.rs:225-229) and sends it upstream, but NEVER echoes X-Request-Id back to the client, never binds it to a tracing::Span across async tasks/SSE streams, and returns non-standard error JSON missing OpenAI's param/code fields.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:225-229, 326-345, 356-376, 674-692`
- **Proposed Technical Solution:** Echo X-Request-Id on every HTTP response (including 200, 400, 401, 429, 499, 502, 503), instrument handlers and spawned SSE tasks with a structured tracing::info_span!(request_id, tenant_id, session_id), and standardize all gateway-generated errors to exact OpenAI {error: {message, type, param, code}} JSON.
- **Alternatives Considered:** Leave error bodies ad-hoc (breaks OpenAI SDK error parsers expecting error.code and error.param).
- **Expected Impact:** Makes log correlation effortless in production incidents and guarantees clean error parsing in every OpenAI SDK.
- **Risks & Trade-offs:** Sanitize caller-supplied X-Request-Id length/characters to prevent log/header injection.
- **Measurable Acceptance Criteria:**
  - Every response carries a valid X-Request-Id header matching structured log spans.
  - All gateway-generated 4xx/5xx bodies validate against OpenAI ErrorResponse schema.
- **Required Regression Tests / Benchmarks:** Integration tests asserting X-Request-Id echo, sanitization of CRLF/oversized IDs, and OpenAI error schema.
- **Definition of Done:** Standardized OpenAI error formatter and request-ID span correlation merged.

## LOOM-SEC (12 Tasks)

### LOOM-SEC-001: Enforce safety screening before cache lookup and forbid caching degraded safe_default responses
- **Category:** `LOOM-SEC` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `S` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-001`
- **Current Problem:** proxy.rs serves Redis cache HITs before consulting loom_brain, and caches responses generated during loom_brain outages (Tier 3 safe_default with blocked=false). Consequently, a prompt-injection attack sent during a brief control-plane outage permanently bypasses prompt-injection blocking via cache HIT for TTL (3600s) even after loom_brain recovers.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:248-315, 615-630`; `rust/loom-proxy/src/router_client.rs:33-44`; `Live probe_4_cache_bypasses_injection_after_outage: after_brain_recovery_status=200, after_brain_recovery_cache=HIT, injection_permanently_bypassed=true`
- **Proposed Technical Solution:** 1) Never write responses to cache when decision_source == "safe_default" or when degraded security mode bypassed inspection. 2) Execute sub-millisecond Rust edge safety pre-screen BEFORE cache lookup (or check safety_policy_epoch embedded in cache key so policy updates immediately invalidate stale cached entries).
- **Alternatives Considered:** Always call Python loom_brain before Redis cache lookup (destroys Loom's sub-millisecond cache-hit latency advantage).
- **Expected Impact:** Closes a critical, empirically reproduced safety bypass while preserving sub-millisecond latency on clean cached traffic.
- **Risks & Trade-offs:** Edge pre-screen adds ~50–150 µs on cache hits; keep it zero-allocation Rust regex/Aho-Corasick/normalization.
- **Measurable Acceptance Criteria:**
  - probe_4_cache_bypasses_injection_after_outage returns HTTP 400 after loom_brain recovers (zero bypass).
  - safe_default responses set X-Loom-Cache: BYPASS (never cached in Redis).
  - Bumping safety_policy_version invalidates prior cache keys immediately.
- **Required Regression Tests / Benchmarks:** wiremock integration test reproducing brain 503 -> recovery -> block flow; micro-benchmark confirming cache-hit p50 < 2 ms.
- **Definition of Done:** Fix merged with permanent regression test proving no post-outage cache bypass.

### LOOM-SEC-002: Fix GeminiDecisionEngine live v1beta contract (ChoiceQuestion.criteria and NoulAnswer.noul)
- **Category:** `LOOM-SEC` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M0` | **Complexity:** `XS` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_official_spec` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** Verified against official google-genai v1beta OpenAPI schema: gemini_engine.py:26 sends invalid "options": [...] instead of required "criteria": {...} on ChoiceQuestion (breaking every live call), and gemini_engine.py:153-158 NEVER reads NoulAnswer.noul (evaluating inj_prob=0.0 and blocked=False on 100% of live responses!).
- **Evidence:** `python/loom_brain/gemini_engine.py:22-34, 153-160`; `Official google-genai SDK source: google/genai/_gaos/types/decisions/noulanswer.py (fields: noul, confidence, type)`; `Official Gemini OpenAPI v1beta: Schema: ChoiceQuestion (required field: criteria object)`; `python/tests/test_gemini_engine.py:29-65 (mocked wrong schema keys)`
- **Proposed Technical Solution:** Replace "options" with rubric-rich "criteria" dict matching LAYA_ROUTING_QUESTIONS; parse NoulAnswer.noul (checking `is not None`, avoiding Python falsy-`or` bug with 0.0!) and ChoiceAnswer.choice/confidence/probabilities; update contract tests to construct real google.genai Decision response objects / Pydantic validation.
- **Alternatives Considered:** Keep dict fallback heuristics alongside .noul (acceptable only as secondary fallback after checking .noul explicitly).
- **Expected Impact:** Makes live Tier 2 Gemini routing and prompt-injection blocking actually function instead of failing silently.
- **Risks & Trade-offs:** Must verify exact google-genai >=3.6.1 Pydantic model names during test execution.
- **Measurable Acceptance Criteria:**
  - GEMINI_DECISION_QUESTIONS validates cleanly against google-genai ChoiceQuestion/NoulQuestion schemas.
  - _parse_response extracts noul=0.97 -> blocked=True and noul=0.0 -> blocked=False cleanly.
  - Contract tests instantiate real SDK answer types rather than hand-crafted invalid dicts.
- **Required Regression Tests / Benchmarks:** Updated test_gemini_engine.py validating real SDK request/response Pydantic models + edge case noul=0.0.
- **Definition of Done:** Schema and parser fixed with strict SDK-type contract tests passing in pytest.

### LOOM-SEC-003: Implement gateway authentication, virtual API keys, and multi-tenant authorization boundaries
- **Category:** `LOOM-SEC` | **Priority:** `P0` | **Type:** `proposed_feature` | **Milestone:** `M1a` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** loom-proxy has zero authentication on /v1/chat/completions, /healthz, and /metrics; any network caller can consume upstream LLM budgets, read metrics, or share cache state.
- **Evidence:** `rust/loom-proxy/src/lib.rs:17-24`; `rust/loom-proxy/src/proxy.rs:217-221`
- **Proposed Technical Solution:** Add Axum authentication middleware supporting Authorization: Bearer <key> (and x-api-key) verified in constant time against SHA-256-hashed virtual keys defined in config/env/Redis, resolving an immutable TenantContext { tenant_id, key_id, role, allowed_tiers, max_budget_usd, rate_limit, cache_namespace }. Keep an explicit opt-in LOOM_AUTH_MODE=disabled_local for zero-key localhost quickstart with loud startup warning.
- **Alternatives Considered:** Delegate auth exclusively to an external reverse proxy (still needs trusted tenant-identity header/JWT verification inside Loom for cache/cancellation/budget isolation).
- **Expected Impact:** Establishes the mandatory security foundation for multi-tenant isolation, budgets, rate limiting, and safe admin operations.
- **Risks & Trade-offs:** Zero-key local quickstart must remain effortless while production configs fail closed if auth is unconfigured.
- **Measurable Acceptance Criteria:**
  - Unauthenticated or invalid-key requests return HTTP 401 OpenAI-compatible JSON when auth is enabled.
  - Authenticated requests inject TenantContext into extensions for downstream cache, cancellation, rate-limit, and billing layers.
  - Key material is hashed in memory/storage and never appears in logs, metrics, or headers.
- **Required Regression Tests / Benchmarks:** Integration tests covering valid key, invalid key, revoked key, tier-restricted key, and local dev mode.
- **Definition of Done:** Auth middleware + TenantContext merged with constant-time verification and tests.

### LOOM-SEC-004: Isolate CancellationRegistry per authenticated tenant and replace client X-Request-Id with server token IDs
- **Category:** `LOOM-SEC` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `XS` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-003`
- **Current Problem:** CancellationRegistry keys active requests globally by unauthenticated X-Loom-Session-Id (enabling any caller to cancel another tenant's streams via DoS) and uses caller-supplied X-Request-Id in Drop::remove_if (duplicate client request IDs break guard cleanup).
- **Evidence:** `rust/loom-proxy/src/cancel.rs:6-34, 45-72`; `rust/loom-proxy/src/proxy.rs:225-241`
- **Proposed Technical Solution:** Key CancellationRegistry by (tenant_id, session_id) using authenticated TenantContext and generate an internal monotonic AtomicU64 token_id for remove_if equality checks (keeping X-Request-Id strictly for tracing/correlation).
- **Alternatives Considered:** HMAC-sign session IDs (unnecessary once scoped to authenticated tenant_id).
- **Expected Impact:** Eliminates cross-tenant cancellation DoS and guard removal races.
- **Risks & Trade-offs:** None.
- **Measurable Acceptance Criteria:**
  - Tenant A sending X-Loom-Session-Id="shared" cannot cancel Tenant B's in-flight request with X-Loom-Session-Id="shared".
  - Two requests from same tenant with identical X-Request-Id still preserve guard cleanup invariants.
- **Required Regression Tests / Benchmarks:** Unit tests in cancel.rs + multi-tenant integration test in proxy_integration.rs.
- **Definition of Done:** Tenant-scoped cancellation with internal AtomicU64 IDs merged and tested.

### LOOM-SEC-005: Gate test and fault-injection headers behind LOOM_ALLOW_TEST_HOOKS (default false) and strip before real upstreams
- **Category:** `LOOM-SEC` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M0` | **Complexity:** `XS` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** loom-proxy unconditionally forwards X-Loom-Test-Force-Low-Confidence (enabling cost-amplification DoS onto paid Tier 2 API) and X-Mock-Force-Status/X-Mock-Force-Tier without checking LOOM_ALLOW_TEST_HOOKS; furthermore .env.example:13, docker-compose.yml:42, and cascade.py:43 all default LOOM_ALLOW_TEST_HOOKS to true.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:245, 383-390, 419-424`; `python/loom_brain/cascade.py:43`; `.env.example:13, deploy/docker-compose.yml:42, docs/SECURITY.md:21`
- **Proposed Technical Solution:** Add allow_test_hooks: bool (default false) to ProxyConfig and CascadePolicy; ignore X-Loom-Test-Force-Low-Confidence and X-Mock-Force-* whenever allow_test_hooks == false, and NEVER forward x-mock-* headers to non-mock providers.
- **Alternatives Considered:** Separate test binary build flag (feature-gating via runtime config defaulting to false is cleaner for CI/chaos testing).
- **Expected Impact:** Closes header-driven Tier-2 cost amplification and unauthorized fault-injection vectors.
- **Risks & Trade-offs:** Existing dev chaos docs/compose override must explicitly set LOOM_ALLOW_TEST_HOOKS=true only in dev/chaos profiles.
- **Measurable Acceptance Criteria:**
  - With default config, sending X-Loom-Test-Force-Low-Confidence or X-Mock-Force-Status: 429 has zero effect.
  - Real provider adapters never emit x-mock-* or x-loom-target-tier unless explicitly configured.
- **Required Regression Tests / Benchmarks:** Rust and Python unit/integration tests verifying hooks are ignored by default and work only when explicitly enabled.
- **Definition of Done:** Default-off test-hook gating enforced across Rust, Python, Compose, and docs.

### LOOM-SEC-006: Harden CORS policy, Compose network bindings, admin/metrics endpoints, and Grafana credentials
- **Category:** `LOOM-SEC` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-003`
- **Current Problem:** loom-proxy sets CorsLayer::permissive(); deploy/docker-compose.yml binds Redis (6379), mock-upstream /admin/profile (8081), loom-brain (8000), Prometheus (9090), and Grafana (3000) to 0.0.0.0 with zero auth, hardcoded Grafana password loom-admin, and GF_AUTH_ANONYMOUS_ENABLED=true.
- **Evidence:** `rust/loom-proxy/src/lib.rs:22`; `deploy/docker-compose.yml:5-6, 19-20, 36-37, 58-59, 83-84, 94-100`; `rust/mock-upstream/src/lib.rs:25`
- **Proposed Technical Solution:** Replace CorsLayer::permissive() with configurable LOOM_CORS_ALLOWED_ORIGINS (default restrictive / localhost dev allowlist); bind internal Compose ports to 127.0.0.1 (or remove public host binding for Redis/loom-brain in prod Compose); move /metrics to optional dedicated internal bind port or require admin/scrape bearer token; require env var for Grafana admin password and disable anonymous access by default.
- **Alternatives Considered:** Keep permissive CORS in code and rely on external WAF (unsafe for local/internal deployments vulnerable to browser CSRF/DNS rebinding).
- **Expected Impact:** Eliminates trivial network compromise of unauthenticated Redis, Grafana, metrics, and chaos admin controls.
- **Risks & Trade-offs:** Dev console must still work smoothly on localhost:5173 via configured CORS allowlist or Vite proxy.
- **Measurable Acceptance Criteria:**
  - Cross-origin requests from unapproved origins are rejected by CORS.
  - Compose binds internal services to 127.0.0.1 only and contains zero hardcoded passwords.
  - /metrics and /admin/* reject unauthenticated external callers when auth is enabled.
- **Required Regression Tests / Benchmarks:** Integration tests for CORS preflight and /metrics auth; docker compose config check.
- **Definition of Done:** Hardened CORS, Compose bindings, and protected admin/metrics merged.

### LOOM-SEC-007: Overhaul prompt-injection defense (untrusted roles only, normalization, multilingual guard, degraded security policy)
- **Category:** `LOOM-SEC` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M3` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-001`, `LOOM-SEC-002`
- **Current Problem:** Offline injection detector uses 6 English regexes + base64 >=36 chars over ALL message roles (including trusted system prompts!). Empirically evaded by 11/12 realistic attacks (multilingual, leetspeak, zero-width chars, short base64, hex/URL, indirect paraphrase) while triggering 5/5 (100%) benign false positives including apps with defensive system prompts. Failures always fail open.
- **Evidence:** `python/loom_brain/heuristics.py:12-19, 82, 93-105, 127-149`; `python/loom_brain/cascade.py:48-70`; `Empirical audit run: Adversarial evasion=11/12 (91.7%), Benign false positives=5/5 (100%)`
- **Proposed Technical Solution:** 1) Scan ONLY untrusted roles (user, tool) and never the application's trusted system prompt. 2) Add Unicode NFKC normalization, zero-width/bidi/homoglyph stripping, and arbitrary-length base64/hex/URL/ROT13 decoding. 3) Integrate an optional fast multilingual ONNX guard model (e.g., DeBERTa/Prompt-Guard) for Stage 1 before Tier 2 Gemini. 4) Implement configurable degraded_security_mode (permissive_dev, balanced_prod, strict_regulated) and action modes (block, audit_header, quarantine_no_tools). Document clearly that classifiers are defense-in-depth, never a sole security boundary.
- **Alternatives Considered:** Rely solely on expanded regex list (cannot generalize to multilingual or paraphrased indirect injections and worsens false positives).
- **Expected Impact:** Eliminates catastrophic blocking of defensive-system-prompt apps, cuts adversarial evasion drastically, and gives operators explicit fail-closed/quarantine guarantees.
- **Risks & Trade-offs:** Multilingual guard model adds ~5–15 ms CPU latency when enabled; mitigate via opt-in ONNX INT8 quantization and async/parallel execution with Stage 1 router.
- **Measurable Acceptance Criteria:**
  - 0% false positives on defensive system prompts and security-documentation benign suite.
  - Adversarial evasion on multilingual/obfuscated/base64/zero-width test suite drops from 91.7% to <15%.
  - strict_regulated mode returns 503 when control plane/Tier 2 safety check is unreachable.
- **Required Regression Tests / Benchmarks:** Expanded adversarial + benign regression suite in tests/test_security_guard.py + BIPIA/JailbreakBench subset evaluation.
- **Definition of Done:** Role-aware normalized guard + optional ONNX classifier + degraded-mode policy tested and documented.

### LOOM-SEC-008: Add SSRF upstream URL validation, per-tenant RPM/TPM rate limiting, and log secret/PII redaction
- **Category:** `LOOM-SEC` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-003`, `LOOM-PROVIDER-001`
- **Current Problem:** Upstream URLs loaded from routing_policy.yaml / env expansion undergo no scheme/host/CIDR SSRF validation (risking access to cloud metadata 169.254.169.254 or internal services); there is no per-tenant RPM/TPM rate limiting and no prompt/secret redaction pipeline for logs.
- **Evidence:** `rust/loom-proxy/src/config.rs:57-62, 147-172`; `rust/loom-proxy/src/proxy.rs:414`
- **Proposed Technical Solution:** Validate configured/reloaded upstream URLs against HTTPS-only + deny-list for link-local/metadata/RFC1918 IPs (with explicit LOOM_ALLOW_PRIVATE_UPSTREAMS=true for local vLLM/Ollama/mock-upstream); implement per-tenant token-bucket RPM & TPM rate limiter (local + optional Redis Lua) returning 429 + Retry-After; enforce structured tracing that never logs Authorization headers, provider keys, or raw prompt/response bodies unless explicitly enabled with PII redaction.
- **Alternatives Considered:** Rely purely on Kubernetes NetworkPolicies (doesn't protect non-K8s bare-metal/Docker deployments).
- **Expected Impact:** Prevents SSRF abuse, noisy-neighbor quota exhaustion, and accidental PII/credential leakage in observability logs.
- **Risks & Trade-offs:** DNS rebinding requires validating resolved socket IPs in custom reqwest DNS resolver, not only static URL strings.
- **Measurable Acceptance Criteria:**
  - Upstream URL pointing to 169.254.169.254 or file:// is rejected at config validation and DNS resolution time.
  - Exceeding tenant RPM or TPM quota returns HTTP 429 with Retry-After and X-RateLimit-* headers.
  - Structured logs contain zero bearer tokens, API keys, or prompt payloads by default.
- **Required Regression Tests / Benchmarks:** Unit/integration tests for SSRF rejection, DNS-resolved IP blocking, RPM/TPM 429 enforcement, and log output assertions.
- **Definition of Done:** SSRF guard, tenant rate limiter, and log redaction merged and verified.

### LOOM-SEC-009: Harden container images, supply-chain security (cargo-audit, npm audit, SBOMs, non-root USER)
- **Category:** `LOOM-SEC` | **Priority:** `P2` | **Type:** `confirmed_defect` | **Milestone:** `M7` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-012`, `LOOM-INFRA-001`
- **Current Problem:** All 3 Dockerfiles run as root with unpinned floating tags and no .dockerignore; frontend npm audit reports 4 high-severity vulnerabilities (domutils <=4.0.2 via @astryxdesign/cli); CI lacks cargo-audit/cargo-deny, pip-audit, and SBOM generation.
- **Evidence:** `rust/loom-proxy/Dockerfile:1-15, rust/mock-upstream/Dockerfile:1-15, python/Dockerfile:1-21`; `npm audit output: 4 high severity vulnerabilities in domutils <=4.0.2 (6 GHSA advisories)`; `.github/workflows/ci.yml:1-72`
- **Proposed Technical Solution:** Add non-root USER (uid 10001) and minimal/distroless runtime layers in all Dockerfiles, add root .dockerignore, pin base image digests, add cargo-audit + cargo-deny + pip-audit + Syft CycloneDX SBOM generation to CI, and override/update vulnerable domutils transitive dep (or upgrade @astryxdesign/cli once upstream patches).
- **Alternatives Considered:** Ignore devDependency npm audit alerts (unacceptable for clean enterprise security scans and CI gates).
- **Expected Impact:** Positions Loom as a supply-chain-trustworthy Rust alternative in the post-2026 LiteLLM compromise landscape.
- **Risks & Trade-offs:** Pinned image digests require automated Dependabot/Renovate updates to avoid stale OS packages.
- **Measurable Acceptance Criteria:**
  - All container images run as non-root user and pass Trivy/Grype with 0 High/Critical OS CVEs.
  - CI runs cargo-deny, pip-audit, npm audit, and emits CycloneDX SBOM artifact.
- **Required Regression Tests / Benchmarks:** CI security workflow execution + container runtime non-root verification.
- **Definition of Done:** All Dockerfiles hardened, CI security gates green, SBOMs attached to builds.

### LOOM-SEC-010: Add virtual API key lifecycle management (zero-downtime rotation, expiry, instant revocation, admin audit log)
- **Category:** `LOOM-SEC` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-003`
- **Current Problem:** Static virtual API keys without rotation, TTL expiry, instant revocation, or audit logging cannot satisfy production enterprise security hygiene.
- **Evidence:** `planning/SECURITY_AUDIT.md (Section 1)`; `rust/loom-proxy/src/lib.rs:17-24`
- **Proposed Technical Solution:** Support dual-active grace-window key rotation, expires_at timestamps, Redis-backed revocation lists with pub/sub cache invalidation, and append-only structured JSON audit events for all auth failures and /admin/* mutations.
- **Alternatives Considered:** Restart proxy to rotate static YAML keys (causes downtime and cannot revoke compromised keys rapidly).
- **Expected Impact:** Enables instant incident response on leaked keys and enterprise compliance auditability.
- **Risks & Trade-offs:** Ensure key revocation check stays O(1) in local memory cache updated via Redis pub/sub with short TTL fallback.
- **Measurable Acceptance Criteria:**
  - Revoking a key rejects subsequent requests across replicas within <100 ms with HTTP 401.
  - Expired keys fail closed automatically; all admin actions emit structured audit log records.
- **Required Regression Tests / Benchmarks:** Integration tests covering dual-key rotation, expiry rejection, instant revocation, and audit log emission.
- **Definition of Done:** Key lifecycle management and audit logging merged and tested.

### LOOM-SEC-011: Add optional egress PII/secret redaction and indirect prompt-injection boundary defense for tool outputs
- **Category:** `LOOM-SEC` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-007`, `LOOM-REL-001`
- **Current Problem:** Loom performs zero egress scanning on upstream completions/error payloads (risking accidental credential/PII leakage) and treats untrusted role="tool" outputs identically to user chat without indirect-injection framing or tool-scope restrictions.
- **Evidence:** `python/loom_brain/heuristics.py:93-105`; `rust/loom-proxy/src/proxy.rs:538-555, 642-656`
- **Proposed Technical Solution:** Add opt-in streaming-safe egress scanner (detecting API key regexes like sk-*, AKIA*, Bearer tokens, and configurable PII patterns) plus dedicated role="tool" indirect prompt-injection scoring that can quarantine tool-calling capability on follow-up turns when high-risk instructions appear inside retrieved documents.
- **Alternatives Considered:** Buffer entire SSE response for egress scanning (breaks TTFT; use rolling sliding-window byte scanner over SSE deltas instead).
- **Expected Impact:** Strengthens defense-in-depth for agentic RAG and tool-calling deployments handling untrusted external content.
- **Risks & Trade-offs:** Rolling-window redaction on SSE streams adds small buffering (e.g., 32–64 bytes lookahead); keep strictly opt-in per tenant.
- **Measurable Acceptance Criteria:**
  - Egress scanner redacts leaked API keys across SSE chunk boundaries without breaking valid JSON SSE frames.
  - Indirect injection embedded in role="tool" triggers dedicated metric and configurable quarantine policy.
- **Required Regression Tests / Benchmarks:** Unit tests for cross-chunk secret redaction in SSE streams and indirect tool-output injection detection.
- **Definition of Done:** Opt-in egress redactor and tool-role indirect injection guard merged and verified.

### LOOM-SEC-012: Support TLS/mTLS and internal service authentication across proxy, control plane, and Redis
- **Category:** `LOOM-SEC` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M7` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-003`, `LOOM-SEC-006`
- **Current Problem:** All internal hops (loom-proxy -> loom_brain, loom-proxy -> Redis, and loom-proxy ingress) run plaintext HTTP/RESP with zero service-to-service authentication; redis crate lacks TLS features in Cargo.toml.
- **Evidence:** `rust/loom-proxy/Cargo.toml:14 (redis features omit tls-rustls)`; `rust/loom-proxy/src/router_client.rs:63-68 (no internal auth header)`; `python/loom_brain/app.py:52-55 (unauthenticated /v1/decide)`
- **Proposed Technical Solution:** Enable `tls-rustls` on `redis` crate (supporting `rediss://` + custom CA bundles), add shared-secret / JWT service auth between loom-proxy and loom_brain (`/v1/decide`), and support optional native rustls TLS/mTLS termination on loom-proxy ingress.
- **Alternatives Considered:** Rely solely on Istio/Linkerd service mesh sidecars (forces Kubernetes/mesh complexity onto non-K8s deployments).
- **Expected Impact:** Enables zero-trust encrypted deployments on VMs, Docker, and multi-AZ clusters without requiring a service mesh.
- **Risks & Trade-offs:** Keep plaintext localhost optional for zero-key dev mode while enforcing TLS/auth in production config templates.
- **Measurable Acceptance Criteria:**
  - loom-proxy connects cleanly to TLS-enabled Redis (`rediss://`) and authenticated loom_brain.
  - Unauthenticated direct POSTs to loom_brain /v1/decide return 401 when internal auth is enabled.
- **Required Regression Tests / Benchmarks:** Integration tests for authenticated proxy->brain calls and TLS Redis connection config.
- **Definition of Done:** Internal service auth and TLS/rediss support merged and documented.

## LOOM-CACHE (10 Tasks)

### LOOM-CACHE-001: Fix cache key completeness, tenant namespacing, policy epochs, and stochastic sampling semantics
- **Category:** `LOOM-CACHE` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-001`, `LOOM-SEC-003`
- **Current Problem:** compute_cache_keys hashes ONLY (model, stream, role+content), completely omitting tenant_id, temperature, top_p, seed, n, max_tokens/max_completion_tokens, stop, tools, tool_choice, response_format, reasoning_effort, message tool_calls/name, model version, and routing/safety policy versions. Furthermore, it caches stochastic temperature>0 requests unconditionally.
- **Evidence:** `rust/loom-proxy/src/cache.rs:33-70`; `rust/loom-proxy/src/proxy.rs:246`; `Live probe_2_cache_param_collision: req_a (temp=0, max_tokens=5) served as HIT to req_b (temp=1.4, max_tokens=4096, response_format=json_object)`
- **Proposed Technical Solution:** Introduce CacheKeyInput hashing: schema_version (v2), tenant_id, routing_policy_epoch, safety_policy_epoch, requested model, stream flag, complete canonicalized messages (including tool_calls, tool_call_id, name, multimodal hashes), temperature, top_p, seed, n, max_tokens, max_completion_tokens, stop, tools, tool_choice, response_format, and reasoning_effort. Default stochastic policy: bypass response cache when temperature > 0.0 and seed.is_none() unless caller passes X-Loom-Cache-Stochastic: true or policy sets cache_stochastic=true.
- **Alternatives Considered:** Hash entire raw request JSON body (breaks key-ordering invariance and includes non-semantic fields like user tracking IDs or X-Request-Id).
- **Expected Impact:** Guarantees semantic correctness, multi-tenant cache isolation, and safe behavior for structured outputs, tools, and creative sampling.
- **Risks & Trade-offs:** Skipping cache on temperature>0 without seed reduces hit rates on default OpenAI calls (default temp=1.0); document clearly and expose per-tenant stochastic_cache_policy option.
- **Measurable Acceptance Criteria:**
  - probe_2_cache_param_collision produces MISS on req_b and never collides across any response-affecting parameter.
  - Tenant A and Tenant B with identical prompts never share Redis cache keys.
  - Changing routing_policy_epoch or safety_policy_epoch invalidates prior keys instantly.
- **Required Regression Tests / Benchmarks:** Exhaustive unit test matrix in cache.rs covering every parameter + tenant isolation integration test.
- **Definition of Done:** Complete v2 cache key implemented and verified across all parameter/tenant combinations.

### LOOM-CACHE-002: Remove semantically destructive recursive whitespace trimming from message canonicalization
- **Category:** `LOOM-CACHE` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `XS` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** cache.rs:15-17 calls s.trim() recursively on every JSON string inside message content, altering semantically significant leading indentation in Python/YAML code blocks, trailing prompt-completion whitespace, and nested structured values.
- **Evidence:** `rust/loom-proxy/src/cache.rs:15-30 (line 17: Value::String(s) => Value::String(s.trim().to_string()))`
- **Proposed Technical Solution:** Preserve exact string bytes in default canonicalization (sort JSON object keys only for deterministic serialization; lowercase role only). Move whitespace trimming to an explicit opt-in cache.canonicalization: strict | trim_outer policy defaulting to strict.
- **Alternatives Considered:** Keep s.trim() only on top-level text (still corrupts code-completion prompts where leading/trailing spaces change tokenization and output).
- **Expected Impact:** Eliminates subtle code/YAML/indentation cache collisions while keeping JSON key-order determinism.
- **Risks & Trade-offs:** Updates existing unit test test_blake3_key_determinism_and_normalization to test strict default + opt-in trim mode.
- **Measurable Acceptance Criteria:**
  - "  def foo():" and "def foo():" produce distinct cache keys under default strict canonicalization.
  - JSON objects with reordered keys still produce identical cache keys.
- **Required Regression Tests / Benchmarks:** Unit tests in cache.rs for strict indentation preservation and opt-in trim behavior.
- **Definition of Done:** Strict canonicalization set as default with unit tests passing.

### LOOM-CACHE-003: Fix broken prefix_key matching, pipeline Redis operations, and add Redis timeouts and background reconnection
- **Category:** `LOOM-CACHE` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M4` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-002`
- **Current Problem:** 1) prefix_window_messages: 4 exceeded 2-message Zipf prefixes, yielding 0 prefix hits (0.0%) in Suite B. 2) put_full_and_prefix does 2 sequential SETEX RTTs and misses do 2 sequential GET+EXISTS RTTs. 3) Redis commands have no explicit timeout. 4) If Redis is down at startup, PrefixCache sets CacheBackend::Disabled permanently and never reconnects.
- **Evidence:** `bench/results/zipf_cache_bench.json:13-15 (prometheus_prefix_cache_hits: 0, prefix_cache_hit_rate_on_misses_pct: 0.0)`; `rust/loom-proxy/src/cache.rs:62-65, 108-136, 177-238`; `configs/routing_policy.yaml:12`
- **Proposed Technical Solution:** 1) Hash hierarchical message boundaries (e.g. messages[..1] system, messages[..2], messages[..min(n-1, window)]) and check longest matching prefix in a single pipelined Redis MGET/EXISTS alongside full_key GET. 2) Pipeline SETEX writes in 1 RTT via redis::pipe(). 3) Configure ConnectionManagerConfig response_timeout (e.g., 50 ms) and connection_timeout (200 ms). 4) Keep lazy/background reconnect loop so Redis startup outages self-heal automatically.
- **Alternatives Considered:** Drop prefix_key from Redis completely until KV-affinity ships (retaining hierarchical prefix hashing enables both accurate prefix reuse telemetry and M4 KV-affinity routing).
- **Expected Impact:** Fixes 0% prefix-hit bug, halves Redis round-trips per miss/write, bounds Redis stall tail latency to 50 ms, and makes Redis recovery automatic.
- **Risks & Trade-offs:** Multi-boundary prefix keys store up to 2–3 tiny metadata entries per conversation; bound max_prefix_depths=3 and use short prefix TTL.
- **Measurable Acceptance Criteria:**
  - Suite B Zipf multi-turn benchmark reports >80% prefix hit rate on shared-prefix misses (up from 0.0%).
  - Redis write and miss lookup each execute in 1 pipelined network round-trip.
  - Starting loom-proxy before Redis starts automatically recovers cache connectivity within 5s once Redis boots.
  - Blackholed Redis fails open within 50 ms.
- **Required Regression Tests / Benchmarks:** Unit + Redis integration tests covering multi-turn prefix match, startup-outage recovery, and timeout fail-open.
- **Definition of Done:** Pipelined, timeout-bounded, auto-reconnecting hierarchical cache merged and verified.

### LOOM-CACHE-004: Implement single-flight request coalescing to prevent cache stampedes and duplicate LLM billing
- **Category:** `LOOM-CACHE` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M4` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-001`, `LOOM-REL-001`
- **Current Problem:** When N concurrent identical requests arrive on a cold cache key (e.g., burst traffic after TTL expiry), all N requests miss Redis simultaneously, call loom_brain N times, and pay upstream LLM providers N times.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:248-315 (no in-flight coalescing map)`
- **Proposed Technical Solution:** Add a per-full_key in-process single-flight table (DashMap<String, Arc<InflightLeader>>) for cacheable requests: the first caller becomes leader, executes routing + upstream, and broadcasts completed JSON or live SSE chunks via tokio::sync::broadcast / watch to waiting followers; if the leader is cancelled or errors, cleanly fail/promote followers without hanging.
- **Alternatives Considered:** Distributed Redis lock (SET NX PX) across replicas (adds latency and lock-expiry complexity; combine local single-flight first, optional Redis lease later).
- **Expected Impact:** Eliminates thundering-herd duplicate billing and latency spikes during traffic bursts on popular prompts.
- **Risks & Trade-offs:** Must NEVER coalesce non-cacheable (stochastic/bypass) requests, and must ensure follower cancellation doesn't cancel the leader unless all followers + leader cancel.
- **Measurable Acceptance Criteria:**
  - 64 concurrent identical cacheable requests on a cold cache produce exactly 1 loom_brain call and 1 upstream LLM call.
  - All 64 clients receive valid HTTP 200 responses; followers report X-Loom-Cache: COALESCED (or HIT).
- **Required Regression Tests / Benchmarks:** wiremock integration test with 64 concurrent requests asserting upstream call count == 1; leader-cancellation handoff test.
- **Definition of Done:** Single-flight coalescer implemented for JSON & SSE with concurrency regression tests.

### LOOM-CACHE-005: Add bounded in-process L1 TinyLFU cache (moka) with max payload size guard ahead of Redis L2
- **Category:** `LOOM-CACHE` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M4` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-001`, `LOOM-RUST-009`
- **Current Problem:** Every cache hit currently incurs a Redis network RTT + deserialization, and streaming responses buffer collected SSE chunks unboundedly in RAM before caching—risking OOM on large 100k-token completions.
- **Evidence:** `rust/loom-proxy/src/cache.rs:73-77, 165-193`; `rust/loom-proxy/src/proxy.rs:528-571`
- **Proposed Technical Solution:** Add optional bounded in-process L1 cache using moka::future::Cache (weighted by byte size, default e.g. 64 MB cap + TTL) ahead of Redis L2, and enforce cache.max_entry_bytes (default 256 KB) skipping cache write when JSON or accumulated SSE bytes exceed the cap.
- **Alternatives Considered:** Unbounded DashMap memory cache (causes OOM under production traffic; moka provides lock-free TinyLFU admission and byte-weighted eviction).
- **Expected Impact:** Boosts hot-key throughput 2–5× with sub-100 µs L1 hits, slashes Redis load, and caps proxy memory strictly.
- **Risks & Trade-offs:** L1 entries across replicas expire asynchronously on TTL; mitigate via short L1 TTL (e.g. min(60s, L2 TTL)) and policy_epoch keying.
- **Measurable Acceptance Criteria:**
  - Hot-key L1 hits require 0 Redis commands and stay strictly below configured max_memory_bytes.
  - Responses exceeding max_entry_bytes stream normally without unbounded buffering or Redis writes.
- **Required Regression Tests / Benchmarks:** Unit tests for byte-weighted eviction & max_entry_bytes skip; benchmark comparing L1+L2 vs L2-only RPS.
- **Definition of Done:** Bounded L1 moka cache and payload size cap merged and benchmarked.

### LOOM-CACHE-006: Implement real provider-native prompt caching adapters and sticky provider affinity
- **Category:** `LOOM-CACHE` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M4` | **Complexity:** `L` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-003`, `LOOM-PROVIDER-002`, `LOOM-COST-002`
- **Current Problem:** Loom's documented prefix caching provides zero actual LLM prefill compute reuse—it only increments a Redis counter. Modern cloud providers (Anthropic, OpenAI, Gemini) offer 75–97% cached-input token discounts (with 1.25x write surcharges) that require provider-specific directives and sticky provider routing.
- **Evidence:** `rust/loom-proxy/src/cache.rs:196-235`; `docs/decisions/ADR-003-prefix-aware-blake3-redis-caching.md`
- **Proposed Technical Solution:** Use hierarchical prefix hashes to detect recurring long prefixes (>=1,024 tokens); inject Anthropic cache_control: {type: ephemeral} breakpoints at system/tool/prefix boundaries, propagate OpenAI prompt_cache_key, integrate Gemini context caching handles, and maintain Redis-backed sticky provider affinity (OpenRouter-style) so follow-up turns route to the warm provider endpoint.
- **Alternatives Considered:** Rely purely on response caching (0% hit rate on unique multi-turn user questions sharing a 10k-token system/RAG prefix).
- **Expected Impact:** Delivers real 50–90% input token cost and TTFT reductions on multi-turn agentic and RAG workloads where exact response caching misses.
- **Risks & Trade-offs:** Anthropic/OpenAI 1.25x cache write fees lose money if prefix is never reused—only enable automatic breakpoint injection when prefix reuse frequency or multi-turn session depth exceeds break-even threshold.
- **Measurable Acceptance Criteria:**
  - Anthropic adapter injects valid cache_control breakpoints on recurring prefixes and parses cache_creation_input_tokens / cache_read_input_tokens.
  - Multi-turn requests with shared prefix stick to the warm provider/endpoint unless unhealthy.
- **Required Regression Tests / Benchmarks:** Unit + mock-provider integration tests verifying cache_control injection, sticky affinity, and break-even gating.
- **Definition of Done:** Provider prompt-caching adapters and sticky affinity shipped with cost-accounting integration.

### LOOM-CACHE-007: Implement KV-cache-aware consistent-hash prefix routing for self-hosted vLLM and SGLang pools
- **Category:** `LOOM-CACHE` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M4` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-003`, `LOOM-PROVIDER-006`
- **Current Problem:** Self-hosted vLLM (PagedAttention APC) and SGLang (RadixAttention) reuse GPU KV caches across turns only when requests with identical prefixes land on the same GPU replica; Loom has no multi-replica prefix-affinity router.
- **Evidence:** `configs/routing_policy.yaml:20-38`; `rust/loom-proxy/src/proxy.rs:392-417`
- **Proposed Technical Solution:** Implement bounded-load consistent hashing (or prefix-trie affinity table keyed on blake3 prefix hashes) over healthy endpoints within a self-hosted tier, falling back to least-loaded healthy replica when the preferred replica's active queue exceeds load_factor_threshold (inspired by SGLang router & llm-d Endpoint Picker).
- **Alternatives Considered:** Round-robin across GPU replicas (destroys prefix cache locality and multiplies TTFT by 3–10x on long system prompts).
- **Expected Impact:** Dramatically lowers GPU prefill FLOPs and TTFT for self-hosted open-weight pools without requiring a separate Envoy/K8s control plane.
- **Risks & Trade-offs:** Hot single prefix can overload one replica unless bounded-load overflow is strictly enforced.
- **Measurable Acceptance Criteria:**
  - Requests sharing a prefix route deterministically to the same healthy replica under normal load (>95% affinity).
  - When preferred replica queue exceeds threshold or circuit opens, overflow routes smoothly to next ring neighbor.
- **Required Regression Tests / Benchmarks:** Multi-replica mock-upstream benchmark measuring prefix-affinity hit rate and load balance under skewed Zipf prefixes.
- **Definition of Done:** Bounded-load prefix-affinity router implemented and verified.

### LOOM-CACHE-008: Evaluate and implement opt-in guardrailed semantic caching
- **Category:** `LOOM-CACHE` | **Priority:** `P3` | **Type:** `research_hypothesis` | **Milestone:** `M8` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `medium` / `research_hypothesis` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-001`, `LOOM-EVAL-003`
- **Current Problem:** Exact blake3 caching misses paraphrased FAQ/support queries, while naive vector similarity caching risks returning dangerously wrong answers for code, math, dates, or numeric-parameter prompts.
- **Evidence:** `docs/decisions/ADR-003-prefix-aware-blake3-redis-caching.md:19, 23`
- **Proposed Technical Solution:** Implement strictly opt-in, tenant-scoped semantic cache behind an embedder + Redis HNSW/vector backend with high default cosine threshold (>=0.96), mandatory entity/number/code-block exact-match guardrails, and offline false-positive evaluation before enabling on any workload.
- **Alternatives Considered:** Default-on semantic cache (rejected due to unacceptable silent correctness regressions on code/numeric queries).
- **Expected Impact:** Additional 10–25% cache hit lift on FAQ/customer-support paraphrase traffic when guardrails confirm <0.5% semantic mismatch.
- **Risks & Trade-offs:** Embedding lookup adds 5–15 ms latency and requires vector index storage; must remain strictly opt-in per route/tenant.
- **Measurable Acceptance Criteria:**
  - False-positive mismatch rate <0.5% on adversarial numeric/code paraphrase eval set.
  - Strictly scoped by tenant_id, model, and policy_epoch.
- **Required Regression Tests / Benchmarks:** Paraphrase precision/recall evaluation benchmark including numeric-difference traps (e.g. '2+2' vs '2+3').
- **Definition of Done:** Opt-in semantic cache shipped with verified guardrail eval report.

### LOOM-CACHE-009: Add LZ4/Zstd payload compression, workload-adaptive TTLs, and HTTP Cache-Control semantics
- **Category:** `LOOM-CACHE` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M4` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-009`, `LOOM-CACHE-005`
- **Current Problem:** Cached JSON and SSE responses are stored uncompressed in Redis with a single flat 3,600s TTL regardless of payload size or prompt volatility, wasting 60–75% of Redis RAM and ignoring standard HTTP Cache-Control directives.
- **Evidence:** `rust/loom-proxy/src/cache.rs:216-237`; `configs/routing_policy.yaml:9-13`
- **Proposed Technical Solution:** Compress cached payloads above 1 KB using fast Rust `lz4_flex` (envelope flag bit, <0.1 ms overhead), honor client `Cache-Control: no-cache / no-store / max-age=<N>` within policy caps, and allow per-tier / per-tenant TTL policies.
- **Alternatives Considered:** Uncompressed storage (exhausts 512 MB Redis quickly on realistic 2–8 KB completions).
- **Expected Impact:** Cuts Redis memory and network bandwidth by 60–75% while giving clients standards-compliant freshness control.
- **Risks & Trade-offs:** Never compress payloads <1 KB where compression overhead exceeds savings.
- **Measurable Acceptance Criteria:**
  - 4 KB LLM JSON responses compress by >=60% in Redis with <0.15 ms p99 compress/decompress time.
  - `Cache-Control: no-store` bypasses read and write cleanly.
- **Required Regression Tests / Benchmarks:** Unit round-trip + compression ratio micro-benchmark + Cache-Control integration tests.
- **Definition of Done:** Adaptive LZ4 cache compression and Cache-Control support merged and benchmarked.

### LOOM-CACHE-010: Add cache poisoning defenses, side-channel header privacy mode, and selective cache invalidation API
- **Category:** `LOOM-CACHE` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-001`, `LOOM-SEC-003`
- **Current Problem:** Operators have no way to purge poisoned or stale cache entries by tenant/model/key without flushing all of Redis (`FLUSHDB`), and exposing `X-Loom-Cache: HIT` unconditionally can enable cross-user existence probing when tenants opt into shared pools.
- **Evidence:** `rust/loom-proxy/src/cache.rs:211-239`; `rust/loom-proxy/src/proxy.rs:292-299`
- **Proposed Technical Solution:** Implement per-tenant cache generation epoch counters in Redis (instant O(1) logical purge via `INCR loom:epoch:<tenant_id>` without `KEYS`/`SCAN` stalls!), expose authenticated `POST /admin/cache/purge`, and add optional `hide_cache_headers_for_unprivileged` privacy toggle.
- **Alternatives Considered:** Redis `SCAN` + `DEL` across millions of keys (slow O(N) and risks Redis latency spikes).
- **Expected Impact:** Provides instant O(1) emergency cache invalidation per tenant/model and mitigates timing/header probing.
- **Risks & Trade-offs:** Logical epoch invalidation lets old entries expire via TTL/LRU automatically without blocking Redis.
- **Measurable Acceptance Criteria:**
  - `POST /admin/cache/purge` for tenant A invalidates 100% of tenant A's cache in <2 ms without affecting tenant B.
- **Required Regression Tests / Benchmarks:** Integration test proving instant per-tenant logical cache purge with zero cross-tenant impact.
- **Definition of Done:** O(1) epoch-based cache invalidation API and header privacy option merged.

## LOOM-REL (7 Tasks)

### LOOM-REL-001: Prevent partial/truncated SSE cache contamination and multi-byte UTF-8 split corruption
- **Category:** `LOOM-REL` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-001`
- **Current Problem:** proxy.rs:540-571 caches an SSE stream whenever byte_stream.next() reaches None without checking for data: [DONE] or a valid finish_reason (caching truncated server-crash streams!). It also calls std::str::from_utf8(&bytes) per arbitrary TCP chunk, silently dropping chunks when a multi-byte UTF-8 character spans a chunk boundary.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:528-571`; `Live probe_5_truncated_sse_cached: first_call_has_done=false, second_call_cache=HIT, second_call_serves_truncated_partial=true`
- **Proposed Technical Solution:** Buffer raw Bytes into an incremental SSE line/event parser (handling split TCP frames and multi-byte UTF-8 cleanly across chunk boundaries), validate that the stream terminated cleanly with data: [DONE] (or provider-equivalent stop event with non-null finish_reason) and contained zero SSE error events, and enforce cache.max_entry_bytes before writing to cache.
- **Alternatives Considered:** String::from_utf8_lossy per chunk (still corrupts split UTF-8 into U+FFFD replacement characters).
- **Expected Impact:** Guarantees cached SSE replays are 100% complete, valid UTF-8, and free of partial-crash contamination.
- **Risks & Trade-offs:** Incremental SSE framing parser must handle CRLF (\r\n) and LF (\n) delimiters and comments (: keepalive).
- **Measurable Acceptance Criteria:**
  - probe_5_truncated_sse_cached never writes partial stream to Redis (second call is MISS).
  - Multi-byte emoji/CJK split mid-codepoint across two HTTP chunks replays byte-identically from cache.
- **Required Regression Tests / Benchmarks:** Unit tests for split-UTF-8 SSE framing + integration tests for truncated streams and error-event streams.
- **Definition of Done:** Validated incremental SSE cache collector merged and tested.

### LOOM-REL-002: Distinguish safe pre-first-byte SSE failover from unsafe mid-stream failover
- **Category:** `LOOM-REL` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-002`, `LOOM-RUST-003`, `LOOM-REL-001`
- **Current Problem:** proxy.rs:499 commits HTTP 200 headers to the client immediately upon receiving upstream headers, before inspecting the first SSE chunk. Thus upstream failures before the first token (or 200-wrapped error frames) cannot fail over, while mid-stream errors never update circuit_breakers or error metrics.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:499-590`
- **Proposed Technical Solution:** Peek/await the first valid SSE data chunk (within ttft_timeout_ms and cancellation select) BEFORE returning Response to the client: if the upstream drops, times out, or sends a 200-wrapped error frame before any output token is emitted, record circuit-breaker failure and transparently fail over to the next tier! Once the first output byte is committed to the client, NEVER retry/fail over (would corrupt output); instead on mid-stream error emit a standardized SSE error event, increment loom_stream_errors_total, and record circuit-breaker failure.
- **Alternatives Considered:** Buffer entire stream before responding (destroys TTFT streaming ergonomics).
- **Expected Impact:** Achieves genuine safe streaming failover where possible without ever stitching corrupted mixed-model outputs.
- **Risks & Trade-offs:** Peeking first chunk adds 0 ms real TTFT overhead (client couldn't render anything before first chunk anyway), provided keepalive comments are skipped safely.
- **Measurable Acceptance Criteria:**
  - Upstream closing or emitting an SSE error before first token triggers transparent failover to fallback tier and returns complete 200 stream.
  - Upstream failing mid-stream after tokens sent does NOT retry, records circuit-breaker failure, increments loom_stream_errors_total, and does NOT cache.
- **Required Regression Tests / Benchmarks:** Integration tests for pre-first-chunk failure (failover succeeds) and mid-stream failure (no retry, CB updated, no cache).
- **Definition of Done:** Pre-first-byte peek + mid-stream error accounting merged and verified.

### LOOM-REL-003: Propagate client disconnects immediately during SSE streams and honor cancellation during body reads
- **Category:** `LOOM-REL` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-003`
- **Current Problem:** During SSE streaming, the spawned task blocks on byte_stream.next() without selecting on tx.closed(), so a client disconnect during a slow generation pause wastes upstream tokens until the next chunk arrives. Additionally, non-streaming upstream_resp.bytes() (proxy.rs:592) and router_client resp.json() (router_client.rs:77) are NOT wrapped in tokio::select! against cancel_token.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:531-559, 592`; `rust/loom-proxy/src/router_client.rs:70-84`
- **Proposed Technical Solution:** Add `_ = tx.closed() => { completed_cleanly = false; break; }` inside the SSE tokio::select! loop so dropping the client TCP stream immediately drops reqwest's upstream byte_stream (closing upstream TCP/HTTP2 stream); wrap upstream_resp.bytes() and router_client resp.json() in tokio::select! with cancel_token.cancelled().
- **Alternatives Considered:** Reduce mpsc channel capacity to 1 (still blocks until upstream emits a chunk if paused).
- **Expected Impact:** Stops wasted upstream GPU decode tokens immediately upon browser tab close, SDK cancel, or superseding session request.
- **Risks & Trade-offs:** None.
- **Measurable Acceptance Criteria:**
  - Dropping client connection during a 5s paused upstream stream aborts the upstream request within <50 ms.
  - Superseding session cancellation aborts slow non-streaming body downloads immediately with 499.
- **Required Regression Tests / Benchmarks:** Integration test with slow upstream body and paused SSE verifying upstream abort latency <50 ms.
- **Definition of Done:** Immediate disconnect and body-read cancellation implemented and tested.

### LOOM-REL-004: Fix failover hop metrics, post-body record_success ordering, duplicate-billing guard, and retry budgets
- **Category:** `LOOM-REL` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-REL-002`, `LOOM-RUST-005`
- **Current Problem:** 1) proxy.rs:482 calls record_success before reading non-streaming body_bytes (proxy.rs:592), then calls record_failure and retries on body_read_error—causing duplicate billing if upstream already generated tokens. 2) last_failed overwrites intermediate hops, losing multi-hop failover telemetry. 3) Unlimited failovers under systemic outage amplify load 3x with zero retry budget.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:380, 401, 463, 477, 482-495, 592-606`
- **Proposed Technical Solution:** Move record_success after full non-streaming body read (or first validated SSE chunk); treat body_read_error as non-retriable by default (or opt-in idempotent retry only) while recording circuit failure; record every failed hop in loom_failover_total; add a sliding-window retry budget (e.g. retries <= 20% of total traffic + min floor) to prevent retry storms during simultaneous multi-provider outages.
- **Alternatives Considered:** Unbounded failover chain walk (causes 3x traffic amplification during correlated cloud outages).
- **Expected Impact:** Prevents retry storms, stops accidental duplicate billing, and makes multi-hop failover metrics accurate.
- **Risks & Trade-offs:** Retry budget intentionally sheds retries under global outage to protect healthy capacity; must be tuned conservatively with clear metrics.
- **Measurable Acceptance Criteria:**
  - 2-hop failover (small -> medium -> frontier) increments failover_total for both hops.
  - Retry amplification stays capped at configured retry_budget_ratio under 100% simultaneous outage.
- **Required Regression Tests / Benchmarks:** Integration tests for multi-hop metrics, body-read failure semantics, and retry-budget exhaustion.
- **Definition of Done:** Accurate failover accounting and retry budget merged and tested.

### LOOM-REL-005: Expand mock-upstream into a realistic deterministic chaos testing platform (Chaos v2)
- **Category:** `LOOM-REL` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M5` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-REL-002`
- **Current Problem:** mock-upstream currently only injects pre-response 429/502 and constant sleep TTFT/ITL; it cannot test mid-stream TCP resets, malformed SSE frames, slow-drip stalls, 200-wrapped error chunks, multi-tier simultaneous outages, tool-call delta streaming, or realistic log-normal latency tails.
- **Evidence:** `rust/mock-upstream/src/chaos.rs:9-192`; `rust/mock-upstream/src/sse.rs:53-188`; `configs/chaos_profile.yaml:1-63`
- **Proposed Technical Solution:** Extend chaos_profile.yaml and mock-upstream with seeded fault modes: mid_stream_abort_rate (drop after k tokens), pre_first_token_abort_rate, malformed_sse_rate, error_in_200_sse_rate, stall_ms, multi-tier correlated outage profiles, realistic log-normal TTFT/ITL distributions, realistic prompt/completion token distributions, and tool_calls SSE delta generation—while keeping existing normal/load_bench/chaos_failover profiles backwards-compatible.
- **Alternatives Considered:** Use external Toxiproxy / chaos mesh (loses OpenAI/SSE semantic awareness like mid-stream tool-call truncation or 200-wrapped errors).
- **Expected Impact:** Gives Loom an unmatched deterministic $0 chaos testing platform for validating production streaming & reliability invariants in CI.
- **Risks & Trade-offs:** Keep load_bench zero-allocation fast path intact for peak throughput testing.
- **Measurable Acceptance Criteria:**
  - Deterministic seeded profiles reproduce mid-stream drop, malformed SSE, 200-error, stalled TTFT, and correlated multi-tier outage scenarios.
  - CI runs automated Chaos v2 test suite verifying zero panics, zero leaked probes, and zero cache corruption.
- **Required Regression Tests / Benchmarks:** Unit tests in mock-upstream + full Chaos v2 integration suite against loom-proxy.
- **Definition of Done:** Chaos v2 profiles and CI chaos regression suite passing.

### LOOM-REL-006: Add slow-consumer write timeout and backpressure bounds to prevent SSE Slowloris resource exhaustion
- **Category:** `LOOM-REL` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M1b` | **Complexity:** `XS` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-REL-003`
- **Current Problem:** In proxy.rs:545, `tx.send(Ok(bytes)).await` waits indefinitely when a slow or malicious client stops reading its TCP socket once the 32-slot channel fills, pinning upstream LLM connections, memory buffers, and concurrency slots forever.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:517, 545-548`
- **Proposed Technical Solution:** Wrap `tx.send(...)` in `tokio::time::timeout(client_write_timeout)` (configurable, default 15s); on timeout, abort upstream stream immediately, skip caching, release `InflightGuard`, and increment `loom_slow_consumer_aborts_total`.
- **Alternatives Considered:** Unbounded mpsc channel (causes OOM under slow clients).
- **Expected Impact:** Protects proxy and upstream inference pools from slow-client / Slowloris connection exhaustion.
- **Risks & Trade-offs:** Set generous default (15s) so legitimately slow mobile clients aren't prematurely cut off.
- **Measurable Acceptance Criteria:**
  - A client that stops draining TCP for >client_write_timeout is cleanly terminated and releases upstream connection + InflightGuard.
- **Required Regression Tests / Benchmarks:** Integration test stalling client body read and verifying upstream abort and loom_slow_consumer_aborts_total == 1.
- **Definition of Done:** Bounded slow-consumer timeout merged and tested.

### LOOM-REL-007: Implement opt-in budget-bounded hedged requests for tail-latency sensitive tiers
- **Category:** `LOOM-REL` | **Priority:** `P3` | **Type:** `research_hypothesis` | **Milestone:** `M8` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `medium` / `research_hypothesis` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-REL-002`, `LOOM-REL-004`, `LOOM-PROVIDER-006`
- **Current Problem:** Cloud LLM APIs suffer severe p99 TTFT spikes (5–20s tail stalls even when median TTFT is 400 ms); reactive failover only triggers after full TTFT timeout.
- **Evidence:** `planning/BENCHMARK_BASELINE.md`; `Dean & Barroso 'The Tail at Scale' hedged request pattern`
- **Proposed Technical Solution:** Implement strictly opt-in hedged execution for multi-endpoint tiers: if the primary endpoint has not produced its first byte within `hedge_delay_ms` (e.g., EWMA p95 TTFT) AND retry/hedge token budget permits (<=5% traffic), dispatch a secondary healthy replica, stream whichever emits the first valid chunk first, and immediately cancel the slower request.
- **Alternatives Considered:** Aggressive low timeouts without hedging (discards primary work even when primary is about to emit at t+50ms).
- **Expected Impact:** Cuts p99 TTFT by 40–70% on noisy cloud providers at <5% extra prefill cost.
- **Risks & Trade-offs:** Cancelling an in-flight cloud prefill may still incur input token charges; strictly opt-in per tier with hard cost/hedge budget.
- **Measurable Acceptance Criteria:**
  - Under simulated 5% 10s TTFT tail faults on Chaos v2, p99 TTFT drops >=50% while extra upstream calls stay <=6%.
- **Required Regression Tests / Benchmarks:** Chaos v2 tail-latency benchmark comparing unhedged vs hedged p95/p99 TTFT and extra token spend.
- **Definition of Done:** Opt-in budget-bounded hedging evaluated and merged.

## LOOM-PROVIDER (9 Tasks)

### LOOM-PROVIDER-001: Build typed Provider & Model Registry with per-provider authentication and secret resolution
- **Category:** `LOOM-PROVIDER` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-004`, `LOOM-RUST-006`
- **Current Problem:** configs/routing_policy.yaml points all 3 tiers to a single unauthenticated ${LOOM_UPSTREAM_URL} mock URL; TierConfig has no provider type, auth header/secret reference, capabilities, context window, or multi-endpoint support.
- **Evidence:** `configs/routing_policy.yaml:20-38`; `rust/loom-proxy/src/config.rs:29-37`; `rust/loom-proxy/src/proxy.rs:412-418`
- **Proposed Technical Solution:** Design routing_policy.yaml v2 schema (with v1 backward compatibility for zero-key mock mode!) introducing providers: (type, base_url, api_key_env/secret_file, region, max_concurrency, headers) and models/tiers: (provider, upstream_model, pricing, capabilities, context_window, failover_chain). Never serialize secret values into /admin/policy or logs.
- **Alternatives Considered:** Hardcode provider enum switch in proxy.rs (inflexible for self-hosted OpenAI-compatible clusters and custom regions).
- **Expected Impact:** Unlocks real production inference routing across heterogeneous cloud and self-hosted backends.
- **Risks & Trade-offs:** Must preserve 1-command zero-key offline quickstart with mock-upstream as default config.
- **Measurable Acceptance Criteria:**
  - Supports multiple distinct providers/credentials simultaneously alongside zero-key mock_upstream.
  - Supports loading secrets from env vars or mounted files (Docker/K8s secrets) without leaking them in debug/JSON output.
- **Required Regression Tests / Benchmarks:** Config parsing unit tests for v1 backward compatibility and v2 multi-provider configs.
- **Definition of Done:** Provider & Model Registry schema and loader merged with strict secret redaction.

### LOOM-PROVIDER-002: Implement native Rust ProviderAdapters (OpenAI-compat, Anthropic Messages, Google Gemini, local engines)
- **Category:** `LOOM-PROVIDER` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `XL` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-001`, `LOOM-PROVIDER-001`, `LOOM-REL-001`
- **Current Problem:** loom-proxy can only speak to mock-upstream; it cannot authenticate to or translate schemas for Anthropic Messages (/v1/messages), native Gemini APIs, or configure OpenAI/Groq/vLLM/SGLang/Ollama/llama.cpp quirks (e.g. stream_options.include_usage, max_completion_tokens).
- **Evidence:** `rust/loom-proxy/src/proxy.rs:409-424`; `configs/routing_policy.yaml:20-38`
- **Proposed Technical Solution:** Implement a clean Rust ProviderAdapter trait (translate_request, translate_response, translate_sse_chunk, extract_usage, classify_error) with 3 high-value adapters: (1) OpenAICompatAdapter (OpenAI, Groq, Together, DeepSeek, Fireworks, vLLM, SGLang, Ollama, llama.cpp), (2) AnthropicAdapter (/v1/messages including system extraction, tool_use/tool_result blocks, and SSE delta translation), and (3) GeminiAdapter (OpenAI-compat + native generateContent multimodal/caching hooks).
- **Alternatives Considered:** Shell out to Python LiteLLM for provider translation (destroys Rust data-plane throughput and reintroduces LiteLLM's dependency/security risks).; Implement 100+ niche providers (rejected—maintenance burden without user value).
- **Expected Impact:** Makes Loom immediately usable with ~95% of real-world cloud and local LLM deployments.
- **Risks & Trade-offs:** Anthropic SSE event translation (content_block_delta, input_json_delta, message_delta usage) has subtle edge cases; require golden fixture tests.
- **Measurable Acceptance Criteria:**
  - OpenAI-compatible JSON, SSE streaming, tool calling, and structured outputs work seamlessly across OpenAI-compat, Anthropic, and Gemini wiremock fixtures.
  - Local Ollama / llama.cpp / vLLM OpenAI endpoints work zero-config via base_url.
- **Required Regression Tests / Benchmarks:** Golden request/response/SSE contract test suite for OpenAI, Anthropic, Gemini, and vLLM/Ollama.
- **Definition of Done:** Three native Rust adapters implemented with golden JSON, SSE, and tool-call contract tests.

### LOOM-PROVIDER-003: Implement provider error normalization and rate-limit-aware routing
- **Category:** `LOOM-PROVIDER` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-PROVIDER-002`, `LOOM-RUST-005`
- **Current Problem:** proxy.rs only checks raw HTTP {429,500,502,503,504}, ignoring Anthropic 529 overloaded_error, Gemini RESOURCE_EXHAUSTED, Retry-After cooldowns, and x-ratelimit-remaining-requests/tokens headers—causing repeated wasted calls into rate-limited providers.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:468-479`
- **Proposed Technical Solution:** Normalize provider errors into canonical classes (RateLimited{retry_after}, Overloaded, ContextLengthExceeded, AuthError, InvalidRequest, ServerError); update per-endpoint cooldown timestamps from Retry-After and track remaining RPM/TPM headroom from provider response headers to proactively deprioritize nearly saturated endpoints.
- **Alternatives Considered:** Wait for 5 consecutive 429s before opening circuit (burns quota and adds tail latency to 5 requests every recovery cycle).
- **Expected Impact:** Faster failover on 429/529 storms and fewer wasted upstream attempts during rate-limit windows.
- **Risks & Trade-offs:** Provider rate-limit headers vary in format (seconds vs duration strings like '1m30s' on OpenAI); parse defensively.
- **Measurable Acceptance Criteria:**
  - Anthropic 529 and Retry-After headers immediately trigger tier cooldown and failover.
  - ContextLengthExceeded (400) optionally escalates to a larger-context tier instead of failing when configured.
- **Required Regression Tests / Benchmarks:** Wiremock tests for Anthropic 529, OpenAI Retry-After/x-ratelimit-remaining, and context-window overflow escalation.
- **Definition of Done:** Error normalizer and rate-limit headroom tracker merged and tested.

### LOOM-PROVIDER-004: Enforce model capability and context-window constraints during routing and failover
- **Category:** `LOOM-PROVIDER` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-PROVIDER-001`, `LOOM-PROVIDER-002`
- **Current Problem:** build_candidate_chain walks failover_chain blindly without checking whether candidate models support vision/audio, tool calling, JSON schema structured outputs, or have enough context window for the prompt—causing silent failures or degraded outputs when failing over (e.g., frontier_reasoning -> local_medium or local_small).
- **Evidence:** `rust/loom-proxy/src/proxy.rs:178-193, 379-408`; `configs/routing_policy.yaml:26, 32, 38`
- **Proposed Technical Solution:** Extract RequiredCapabilities { needs_vision, needs_audio, needs_tools, needs_json_schema, min_context_tokens, min_quality_floor } from each incoming request; filter both router candidates and failover_chain strictly to compliant models, returning clear HTTP 422/503 if no eligible model satisfies hard constraints (e.g., never silently drop vision or tools during failover).
- **Alternatives Considered:** Attempt upstream and react to 400 errors (wastes RTT and fails inconsistently across providers).
- **Expected Impact:** Eliminates broken failovers on multimodal, long-context, and agentic tool workloads.
- **Risks & Trade-offs:** Requires accurate capability metadata in model registry; provide sensible conservative defaults.
- **Measurable Acceptance Criteria:**
  - A 64k-token or vision+tools request never routes or fails over to an 8k text-only model.
  - Quality-floor header/policy (e.g., X-Loom-Min-Tier) constrains failover chain cleanly.
- **Required Regression Tests / Benchmarks:** Unit tests for candidate filtering + integration tests for vision/tool/context-length failover eligibility.
- **Definition of Done:** Capability and context-window enforcement integrated into routing and failover.

### LOOM-PROVIDER-005: Add GET /v1/models, POST /v1/embeddings, and evaluated POST /v1/responses endpoints
- **Category:** `LOOM-PROVIDER` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-PROVIDER-002`
- **Current Problem:** loom-proxy only exposes POST /v1/chat/completions; OpenAI SDKs, IDE agents (Cursor/Continue/Codex), and RAG pipelines routinely require GET /v1/models for discovery, POST /v1/embeddings, and increasingly POST /v1/responses.
- **Evidence:** `rust/loom-proxy/src/lib.rs:18-22`
- **Proposed Technical Solution:** Prioritize by user value: 1) Ship GET /v1/models immediately (returning virtual alias "auto" + configured tier/model IDs with capabilities). 2) Ship POST /v1/embeddings with exact blake3 caching + provider failover (high cache hit ROI in RAG!). 3) Implement stateless pass-through + translation for POST /v1/responses targeting OpenAI/compatible reasoning models.
- **Alternatives Considered:** Implement every legacy OpenAI endpoint (/v1/completions, /v1/edits, /v1/assistants) — rejected as low-value bloat.
- **Expected Impact:** Enables true drop-in compatibility with OpenAI ecosystem tools, coding agents, and RAG pipelines.
- **Risks & Trade-offs:** /v1/responses stateful previous_response_id requires sticky provider/session tracking; support stateless mode first and document stateful constraints.
- **Measurable Acceptance Criteria:**
  - GET /v1/models returns OpenAI ListModels JSON including "auto" and configured models.
  - POST /v1/embeddings supports caching, failover, and usage/cost accounting.
  - POST /v1/responses forwards/streams non-stateful requests cleanly.
- **Required Regression Tests / Benchmarks:** Integration tests using official OpenAI client schema fixtures for /v1/models, /v1/embeddings, and /v1/responses.
- **Definition of Done:** /v1/models and /v1/embeddings live; /v1/responses phase 1 verified.

### LOOM-PROVIDER-006: Add EWMA health-, latency-, concurrency-, and region-aware load balancing within tiers
- **Category:** `LOOM-PROVIDER` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-PROVIDER-001`, `LOOM-RUST-005`
- **Current Problem:** Each tier in routing_policy.yaml maps to a single static upstream_url; Loom cannot load-balance across multiple GPU replicas, multiple API keys, or regional endpoints (e.g., EU data residency).
- **Evidence:** `configs/routing_policy.yaml:20-38`; `rust/loom-proxy/src/config.rs:29-37`
- **Proposed Technical Solution:** Allow each tier to define a pool of weighted endpoints tagged with region/residency; score healthy endpoints via Power-of-Two-Choices (P2C) using EWMA TTFT + active inflight count + error rate, constrained by tenant regional affinity (e.g., region=eu-west).
- **Alternatives Considered:** Simple round-robin (sends traffic into degraded slow replicas).
- **Expected Impact:** Improves tail latency across multi-replica local GPU clusters and supports EU/US data-residency routing.
- **Risks & Trade-offs:** Must combine cleanly with LOOM-CACHE-007 prefix affinity for self-hosted pools.
- **Measurable Acceptance Criteria:**
  - P2C EWMA balancer shifts >85% traffic away from a degraded high-TTFT replica within 5 seconds.
  - Region-constrained tenant requests never leave approved regional endpoints.
- **Required Regression Tests / Benchmarks:** Simulation test with 1 fast + 1 slow mock replica verifying EWMA shift and region enforcement.
- **Definition of Done:** Multi-endpoint EWMA + regional load balancer merged and tested.

### LOOM-PROVIDER-007: Add versioned dynamic pricing and capability catalog sync (offline-first)
- **Category:** `LOOM-PROVIDER` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-PROVIDER-001`, `LOOM-COST-002`
- **Current Problem:** Model token prices are hardcoded in routing_policy.yaml and duplicated in python/loom_eval/runner.py:27-31; provider pricing changes frequently (including cached read/write and reasoning token rates), causing stale cost accounting.
- **Evidence:** `configs/routing_policy.yaml:24-37`; `python/loom_eval/runner.py:27-31`
- **Proposed Technical Solution:** Maintain a single versioned JSON/YAML pricing & capability catalog bundled in the repo (offline-first, zero-key safe) with fields for input, cached_input_read, cached_input_write, output, reasoning_output, context_window, and capabilities; support optional manual/periodic refresh CLI and local YAML overrides.
- **Alternatives Considered:** Mandatory runtime HTTP fetch from remote pricing JSON at startup (violates Zero-Key Offline Guarantee and creates startup failure mode).
- **Expected Impact:** Single source of truth for Rust proxy and Python eval with accurate multi-component token pricing.
- **Risks & Trade-offs:** Bundled catalog requires periodic PR updates; version stamp makes pricing provenance auditable.
- **Measurable Acceptance Criteria:**
  - Both loom-proxy and loom_eval read the same catalog schema with zero duplicated pricing tables.
  - Zero network access required at startup.
- **Required Regression Tests / Benchmarks:** Unit tests validating catalog parsing and local override precedence.
- **Definition of Done:** Unified offline-first pricing/capability catalog shipped.

### LOOM-PROVIDER-008: Add active local-engine discovery and GPU queue-depth health probing for vLLM, SGLang, and Ollama
- **Category:** `LOOM-PROVIDER` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M4` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-PROVIDER-006`, `LOOM-CACHE-007`
- **Current Problem:** Self-hosted inference engines (vLLM, SGLang, Ollama) dynamically load/unload models and expose live GPU queue depth (`vllm:num_requests_waiting`, `kv_cache_usage_perc`), none of which Loom currently inspects when routing.
- **Evidence:** `configs/routing_policy.yaml:20-38`; `planning/COMPETITIVE_ANALYSIS.md (llm-d / vLLM / SGLang integration)`
- **Proposed Technical Solution:** Add optional background poller for self-hosted endpoints querying `/v1/models` (or Ollama `/api/tags`) and Prometheus `/metrics` (`num_requests_waiting`, `gpu_cache_usage_perc`) every 2–5s, feeding real GPU saturation directly into Loom's EWMA/KV-affinity scorer.
- **Alternatives Considered:** Infer saturation purely from client-side TTFT (lags actual GPU KV-cache exhaustion by seconds).
- **Expected Impact:** Prevents GPU OOM/preemption cascades on self-hosted clusters and auto-discovers loaded local models.
- **Risks & Trade-offs:** Metric names differ slightly across vLLM/SGLang versions; parse defensively with graceful fallback to EWMA TTFT.
- **Measurable Acceptance Criteria:**
  - Simulated vLLM replica reporting 95% KV-cache utilization automatically sheds new traffic to less loaded replicas.
- **Required Regression Tests / Benchmarks:** Mock vLLM /metrics + /v1/models integration test verifying load shift.
- **Definition of Done:** Local engine discovery and queue-depth health prober merged.

### LOOM-PROVIDER-009: Add enterprise cloud auth adapters for Azure OpenAI, AWS Bedrock (SigV4), and Google Vertex AI
- **Category:** `LOOM-PROVIDER` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M7` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-PROVIDER-002`, `LOOM-SEC-008`
- **Current Problem:** Enterprise teams governed by VPC/SOC2/HIPAA contracts typically consume frontier models via Azure OpenAI, AWS Bedrock, or Vertex AI rather than direct consumer API keys.
- **Evidence:** `configs/routing_policy.yaml:20-38`; `planning/COMPETITIVE_ANALYSIS.md`
- **Proposed Technical Solution:** Extend ProviderAdapter with modular auth signers: Azure OpenAI (`api-key` + `api-version` deployment URLs), AWS Bedrock Converse API (SigV4 signing), and Google Vertex AI (ADC/OAuth2 bearer token refresh), gated behind Cargo features so lean single-binary builds stay minimal.
- **Alternatives Considered:** Require users to run an external auth proxy in front of Bedrock/Vertex (adds extra network hop and ops burden).
- **Expected Impact:** Unlocks enterprise cloud adoption without pulling in 100 niche provider adapters.
- **Risks & Trade-offs:** AWS SigV4 and GCP OAuth token refresh must cache credentials safely and never block async worker threads.
- **Measurable Acceptance Criteria:**
  - Azure OpenAI, Bedrock Converse, and Vertex AI request/streaming fixtures pass unit & wiremock signature/translation tests.
- **Required Regression Tests / Benchmarks:** Golden signing + streaming fixture tests for Azure, Bedrock, and Vertex.
- **Definition of Done:** Enterprise cloud auth adapters implemented behind clean feature flags and documented.

## LOOM-ML (10 Tasks)

### LOOM-ML-001: Fix cascade confidence threshold degeneracy where CPU Laya outputs are discarded 100% in zero-key mode
- **Category:** `LOOM-ML` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M3` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-EVAL-001`
- **Current Problem:** In bench/results/eval_summary.json, cascade produced bit-for-bit identical accuracy (90.00%), F1 (0.9022), under-route (16.67%), and cost ($1,532.73) as heuristic_only while burning 549 ms p50 / 2,061 ms p95 CPU time running Laya, because Laya's answer_confidence fell below 0.85 and escalated to heuristic_fallback—even discarding Laya's 0% frontier->small under-routing!
- **Evidence:** `bench/results/eval_summary.json:25-39 vs 73-87`; `frontend/src/data/benchmarks.ts:248-258 (even 'What is the capital of Japan?' took 497ms in Laya then fell back to heuristic_fallback)`; `python/loom_brain/cascade.py:71-103`
- **Proposed Technical Solution:** 1) Instrument and log per-tier escalation rate and confidence histograms in loom_eval and /v1/decide telemetry. 2) Calibrate Laya's decision probabilities (temperature scaling on held-out calibration split) and support per-class / asymmetric thresholds (lower threshold for escalating UP to frontier_reasoning, higher threshold for downgrading to local_small). 3) When Tier 2 is running offline heuristic fallback (no GEMINI_API_KEY), NEVER overwrite a valid Laya prediction with regex heuristics unless Laya errored or detected safety/multimodal.
- **Alternatives Considered:** Simply lower LOOM_LOCAL_CONFIDENCE_THRESHOLD blindly to 0.50 (uncalibrated; risks under-routing without asymmetric class thresholds).
- **Expected Impact:** Stops wasting 2 seconds of CPU per request only to throw away the ML model's prediction; eliminates immediate cascade regression.
- **Risks & Trade-offs:** Without live Gemini, Laya alone does not score prompt injection; keep role-aware edge safety guard independent of Tier 1 tier routing.
- **Measurable Acceptance Criteria:**
  - In zero-key offline mode, cascade never degrades Laya's routing accuracy by overwriting it with weaker regex heuristics.
  - loom_eval reports explicit Tier-1 acceptance rate, Tier-2 escalation rate, and confidence calibration ECE.
- **Required Regression Tests / Benchmarks:** Unit tests in test_cascade_api.py verifying zero-key Laya retention + calibrated threshold sweep in loom_eval.
- **Definition of Done:** Cascade degeneracy fixed, escalation metrics exposed, and verified in loom_eval.

### LOOM-ML-002: Preserve multimodal payloads (images, audio, PDFs) in GeminiDecisionEngine._build_input
- **Category:** `LOOM-ML` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M0` | **Complexity:** `S` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_official_spec` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-002`
- **Current Problem:** cascade.py routes multimodal payloads directly to Tier 2 gemini-decision-1, but gemini_engine.py:127-129 runs extract_text_from_messages(messages) which strips ALL image_url, input_audio, and PDF parts, sending only plain text to Gemini.
- **Evidence:** `python/loom_brain/gemini_engine.py:126-130`; `python/loom_brain/cascade.py:53-56`; `Official google-genai SDK: DecisionInputContentParam accepts TextContent, ImageContent, DocumentContent, AudioContent, VideoContent`
- **Proposed Technical Solution:** Translate OpenAI multimodal message content arrays into typed google-genai DecisionInputContent blocks (TextContent, ImageContent via base64/URI, AudioContent, DocumentContent for PDFs) with size/format validation and safe fallback if media URI is unreachable.
- **Alternatives Considered:** Always route multimodal payloads unconditionally to frontier_reasoning without calling Gemini (misses multimodal prompt injection hidden inside images/PDFs!).
- **Expected Impact:** Enables genuine multimodal complexity routing and visual/document prompt-injection detection on Tier 2.
- **Risks & Trade-offs:** Fetching arbitrary remote image_url URLs inside loom_brain introduces SSRF risk—pass data URIs directly or validate remote URLs via SSRF guard.
- **Measurable Acceptance Criteria:**
  - OpenAI image_url (base64 data URI), input_audio, and PDF blocks serialize to valid DecisionInputContentParam arrays.
  - Contract tests verify non-text blocks are present in client.decisions.create(input=...).
- **Required Regression Tests / Benchmarks:** Contract tests in test_gemini_engine.py for image, audio, and PDF multimodal inputs.
- **Definition of Done:** Multimodal DecisionInputContent translation implemented with SSRF-safe URI handling and tests.

### LOOM-ML-003: Unify routing_policy.yaml loading in loom_brain, fix LayaEngine thread safety, and unblock /readyz during startup
- **Category:** `LOOM-ML` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M3` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** 1) loom_brain never reads configs/routing_policy.yaml (thresholds/safe_default drift silently from loom-proxy). 2) LayaEngine claims thread-safety but uses unbounded asyncio.to_thread with no load lock (concurrent cold requests race to load duplicate 421M models) and no concurrency semaphore (OpenMP CPU thrashing). 3) app.py:38 blocks FastAPI lifespan synchronously, so /healthz and /readyz cannot answer while weights load.
- **Evidence:** `python/loom_brain/app.py:25-42`; `python/loom_brain/cascade.py:22-45`; `python/loom_brain/laya_engine.py:70, 87-110`
- **Proposed Technical Solution:** Load cascade policy from LOOM_ROUTING_POLICY_PATH (with env overrides); add threading.Lock around LayaEngine.load() + configurable asyncio.Semaphore(LOOM_MAX_INFERENCE_CONCURRENCY) + torch.set_num_threads tuning; spawn weight preload in a background asyncio task inside lifespan so /healthz returns 200 and /readyz genuinely returns 503 until warmup completes.
- **Alternatives Considered:** Use Gunicorn multi-worker processes (multiplies 1.7 GB Laya RAM footprint by N workers).
- **Expected Impact:** Eliminates config drift, double-loading OOM races, CPU thread thrashing, and broken Kubernetes readiness probes.
- **Risks & Trade-offs:** Requests arriving before background load finishes will cleanly escalate/degrade rather than hang.
- **Measurable Acceptance Criteria:**
  - Changing local_confidence_threshold or safe_default_tier in routing_policy.yaml takes effect in loom_brain.
  - Concurrent cold predict() calls invoke laya.load() exactly once.
  - /readyz returns 503 during startup warmup and 200 immediately after warmup completes.
- **Required Regression Tests / Benchmarks:** Unit tests for YAML loading, concurrent cold-start lock, and background startup /readyz 503 -> 200 transition.
- **Definition of Done:** Unified config, thread-safe bounded LayaEngine, and non-blocking readiness probe merged.

### LOOM-ML-004: Implement Fast-First Hierarchical Cascade (Stage 0 structural gates -> Stage 1 fast CPU classifier -> Stage 2 escalation)
- **Category:** `LOOM-ML` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M3` | **Complexity:** `L` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-ML-001`, `LOOM-ML-003`, `LOOM-EVAL-001`
- **Current Problem:** Running a 421M ModernBERT-large model on CPU for every cache miss adds 502 ms p50 / 1,680 ms p95 / 13,063 ms p99 latency—far slower than many lightweight LLM TTFTs—while heuristics.py alone collapses to 33.3% accuracy on OOD prompts.
- **Evidence:** `bench/results/eval_summary.json:41-55 (Laya CPU p50=502ms, p95=1680ms, p99=13063ms)`; `Empirical OOD stress test: heuristics.py accuracy=33.3%, frontier under-route=100%`; `Empirical 5-fold CV: TF-IDF+LR p50=0.049ms, p95=0.149ms`
- **Proposed Technical Solution:** Invert the decision cascade to Fast-First: Stage 0 (<0.2 ms structural/capability/token-length/explicit-model gates + routing cache) -> Stage 1 (<5–10 ms calibrated lightweight CPU classifier: TF-IDF/embedding/small-ONNX with selective abstention) -> Stage 2 (GPU Laya or fixed gemini-decision-1 ONLY for the uncertain middle band, multimodal payloads, or suspected adversarial inputs) -> Stage 3 safe default.
- **Alternatives Considered:** Always run 421M Laya on CPU first (unviable latency and $37/1M CPU compute cost); always call Gemini Decision 1 (violates Zero-Key Offline mode and adds 150–400 ms network RTT to every miss).
- **Expected Impact:** Cuts CPU decision p95 latency by >100x (2,061 ms -> <15 ms blended) while cutting Tier 2 cloud API spend by 75–85%.
- **Risks & Trade-offs:** Stage 1 abstention band must be calibrated empirically so hard prompts are escalated rather than under-routed.
- **Measurable Acceptance Criteria:**
  - Blended CPU p95 routing latency <15 ms on 4 vCPUs.
  - Strictly dominates current cascade on cost-quality-latency Pareto frontier on held-out OOD benchmarks.
- **Required Regression Tests / Benchmarks:** Ablation benchmark in loom_eval comparing Stage 0, Stage 1, Laya, Gemini, and Fast-First Cascade.
- **Definition of Done:** Fast-First cascade implemented, configurable via routing_policy.yaml, and verified on held-out eval.

### LOOM-ML-005: Add quantized ONNX Runtime (INT8) router inference with optional in-proxy Rust ort execution and dynamic micro-batching
- **Category:** `LOOM-ML` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M3` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-ML-004`
- **Current Problem:** PyTorch CPU inference for 421M ModernBERT-large has massive memory (2+ GB), 4.58 GB CUDA wheel bloat, and 502–1,680 ms latency; moreover every cache miss pays an extra localhost HTTP hop to Python.
- **Evidence:** `bench/results/eval_summary.json:49-51`; `python/uv.lock audit: 4.58 GB nvidia-* + 7.16 GB torch wheels`
- **Proposed Technical Solution:** Export Stage 1 classifier (and optional quantized encoder) to INT8 ONNX Runtime: support (a) lightweight Python onnxruntime backend with dynamic micro-batching (batch window 2–5 ms, max batch 16) eliminating PyTorch dependency for CPU deployments, and (b) optional Cargo feature `embedded-onnx` using `ort` + `tokenizers` inside loom-proxy to run Stage 1 in-process with zero Python hop.
- **Alternatives Considered:** Pure Candle Rust port of Laya (higher maintenance burden for custom decision heads compared to standard ONNX Runtime).
- **Expected Impact:** Eliminates 3+ GB PyTorch/CUDA runtime in standard CPU deployments and drops Stage 1 p95 latency below 10 ms.
- **Risks & Trade-offs:** INT8 quantization can slightly shift output logits; re-run post-quantization temperature calibration on held-out split.
- **Measurable Acceptance Criteria:**
  - INT8 ONNX Stage 1 p95 <10 ms on 4 CPU cores with <1% Macro-F1 delta vs FP32.
  - Optional in-proxy Rust mode runs without starting Python loom_brain at all.
- **Required Regression Tests / Benchmarks:** Latency/RSS/accuracy comparison: FP32 PyTorch vs INT8 ONNX Python vs embedded Rust ort.
- **Definition of Done:** Quantized ONNX inference path and optional Rust ort feature benchmarked and documented.

### LOOM-ML-006: Implement routing decision cache (separate from full response cache)
- **Category:** `LOOM-ML` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M3` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-ML-004`, `LOOM-CACHE-005`
- **Current Problem:** When a prompt bypasses the response cache (e.g., temperature>0, stream=true after stream=false, cache bypass, or minor sampling change), loom-proxy re-runs the entire ML decision cascade from scratch even though the optimal model tier is identical.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:248-346`
- **Proposed Technical Solution:** Add a lightweight L1/Redis routing decision cache keyed by blake3(routing_policy_epoch | routing_feature_signature(messages, tools, multimodal)) storing (tier, confidence, decision_source) with short TTL (e.g., 300s)—bypassed when prompt-injection screening is required unless safety_policy_epoch matches.
- **Alternatives Considered:** Reuse full response cache only (misses completely on stochastic temp>0 requests where response cannot be cached but routing tier CAN be cached!).
- **Expected Impact:** Cuts decision-plane load by 40–70% on stochastic and repeated-template agent workflows.
- **Risks & Trade-offs:** Must include safety_policy_epoch and never cache decisions produced by Tier 3 safe_default.
- **Measurable Acceptance Criteria:**
  - Repeated temperature=0.8 prompts hit the routing decision cache in <0.5 ms while still calling upstream for fresh generation.
  - Policy version bump invalidates routing decision cache immediately.
- **Required Regression Tests / Benchmarks:** Integration test verifying 2nd stochastic request skips /v1/decide while still hitting upstream.
- **Definition of Done:** Routing decision cache implemented with metrics (loom_decision_cache_hits_total) and tests.

### LOOM-ML-007: Implement probability calibration (temperature scaling) and conformal selective-classification thresholds
- **Category:** `LOOM-ML` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M3` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-ML-004`, `LOOM-EVAL-002`
- **Current Problem:** Loom uses a hardcoded uncalibrated scalar threshold (0.85) across all classes without measuring Expected Calibration Error (ECE) or controlling asymmetric under-routing risk.
- **Evidence:** `configs/routing_policy.yaml:3`; `python/loom_brain/cascade.py:36, 75`
- **Proposed Technical Solution:** Fit post-hoc temperature scaling + split conformal prediction quantiles on a held-out calibration dataset so operators configure a target under-routing risk tolerance alpha (e.g., alpha=0.03) rather than guessing arbitrary raw confidence cutoffs.
- **Alternatives Considered:** Manual threshold tuning per model (breaks whenever model weights or prompt domain changes).
- **Expected Impact:** Provides mathematically grounded risk-controlled escalation and eliminates threshold degeneracy bugs.
- **Risks & Trade-offs:** Requires at least ~300–500 labeled calibration samples representative of target domain.
- **Measurable Acceptance Criteria:**
  - Calibration reduces ECE by >=40% on held-out validation split.
  - Conformal risk threshold controls severe under-routing within alpha +/- 0.02 on held-out test split.
- **Required Regression Tests / Benchmarks:** Calibration reliability diagram + ECE/Brier/conformal coverage metrics in loom_eval.
- **Definition of Done:** Calibration & conformal threshold fitter integrated into loom_eval and loom_brain.

### LOOM-ML-008: Add context-length, tool-schema, task-type, and multi-turn structural features to routing decisions
- **Category:** `LOOM-ML` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M3` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-001`, `LOOM-ML-004`
- **Current Problem:** extract_text_from_messages flattens all messages into one string discarding roles, token count, turn depth, tool schema complexity, and structured JSON output requirements—and silently truncates long contexts inside ModernBERT's 512-token window.
- **Evidence:** `python/loom_brain/heuristics.py:93-105`; `python/loom_brain/laya_engine.py:104-106`
- **Proposed Technical Solution:** Pass rich structured request metadata from loom-proxy to loom_brain (estimated_prompt_tokens, turn_count, tool_count, has_response_format_schema, multimodal_types, last_user_turn vs head+tail smart truncation) so routing models exploit context-length, tool-orchestration, and task-specific complexity signals.
- **Alternatives Considered:** Send entire 128k-token prompt verbatim to loom_brain over HTTP (wastes bandwidth, RAM, and gets truncated at token 512 anyway!).
- **Expected Impact:** Improves routing accuracy on long-context, RAG, and multi-tool agent requests while shrinking proxy->brain payload size.
- **Risks & Trade-offs:** Smart head+tail truncation must preserve recent user turns for safety/injection scanning.
- **Measurable Acceptance Criteria:**
  - 100k-token prompts transfer compact head+tail summaries + exact metadata to loom_brain in <2 ms.
  - Tool-heavy and JSON-schema prompts factor schema complexity into tier selection.
- **Required Regression Tests / Benchmarks:** Unit tests for smart truncation & metadata extraction; accuracy ablation on long-context/tool prompts.
- **Definition of Done:** Structured feature extraction integrated across Rust DecideRequest and Python Stage 0/1/2.

### LOOM-ML-009: Implement zero-latency shadow routing and canary evaluation mode in loom-proxy / loom_brain
- **Category:** `LOOM-ML` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M3` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-ML-004`
- **Current Problem:** Operators have no safe way to evaluate a new routing model (e.g., distilled ONNX Student or updated confidence thresholds) on live production traffic before letting it control real model selection.
- **Evidence:** `python/loom_brain/cascade.py:46-107`; `rust/loom-proxy/src/router_client.rs:49-94`
- **Proposed Technical Solution:** Support configuring a `shadow_router` alongside the `active_router` with configurable `shadow_sample_rate` (e.g., 10%): fire shadow evaluation asynchronously (`tokio::spawn` / background task) off the critical response path, logging agreement matrix, latency delta, and counterfactual cost delta to Prometheus + structured logs.
- **Alternatives Considered:** Direct cutover from offline eval only (misses real production prompt-distribution shifts).
- **Expected Impact:** De-risks every future ML router upgrade and provides continuous real-world validation data.
- **Risks & Trade-offs:** Bound shadow concurrency semaphore so shadow inference never starves active traffic.
- **Measurable Acceptance Criteria:**
  - Shadow routing adds 0 ms to client response latency and records agreement + counterfactual cost metrics cleanly.
- **Required Regression Tests / Benchmarks:** Integration test verifying shadow router runs asynchronously and fails silently if shadow backend errors.
- **Definition of Done:** Shadow & canary routing mode merged with metrics and tests.

### LOOM-ML-010: Add multi-turn conversation trajectory and escalation-stickiness routing (anti-ping-pong hysteresis)
- **Category:** `LOOM-ML` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M4` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-ML-008`, `LOOM-CACHE-006`
- **Current Problem:** Stateless per-turn routing can bounce a single multi-turn session erratically (`frontier -> small -> frontier`), degrading conversational coherence, failing user correction turns ('that was wrong, fix it'), and thrashing provider prompt caches.
- **Evidence:** `python/loom_brain/cascade.py:46-107`; `python/loom_brain/heuristics.py:152-217`
- **Proposed Technical Solution:** Track lightweight session tier history (via `X-Loom-Session-Id` / prefix hash in L1/Redis): detect user dissatisfaction/correction signals to escalate tier automatically, and apply configurable hysteresis (sticky floor for N turns unless prompt clearly resets topic) to protect both quality and KV-cache warmth.
- **Alternatives Considered:** Always lock entire session to Turn 1's tier (overpays when Turn 1 was hard but follow-ups are trivial formatting).
- **Expected Impact:** Improves multi-turn conversational quality and boosts prompt-cache hit rates simultaneously.
- **Risks & Trade-offs:** Hysteresis window must be tunable so users aren't permanently stuck on frontier after one complex turn.
- **Measurable Acceptance Criteria:**
  - User correction follow-up ('that code failed with KeyError, fix it') escalates at least one tier automatically.
  - Multi-turn ablation shows higher quality and lower cache-write churn vs stateless turn routing.
- **Required Regression Tests / Benchmarks:** Multi-turn conversation routing tests in pytest + multi-turn eval harness.
- **Definition of Done:** Trajectory-aware escalation and hysteresis shipped and evaluated.

## LOOM-COST (5 Tasks)

### LOOM-COST-001: Fix fabricated streaming token and cost-saved accounting via SSE usage extraction
- **Category:** `LOOM-COST` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M1a` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-REL-001`
- **Current Problem:** For stream=true, proxy.rs:503 computes completion_est = req.max_tokens.unwrap_or(24) BEFORE reading a single token, inflating X-Loom-Cost-Saved-Usd and loom_cost_saved_usd_total by >4,000x when callers pass max_tokens=4096 for a short reply, and writing that bogus number into CachedPayload.
- **Evidence:** `rust/loom-proxy/src/proxy.rs:503-510, 567-569`; `Live probe_6_stream_cost_inflation: 1-token stream with max_tokens=4096 reported X-Loom-Cost-Saved-Usd=0.061070`
- **Proposed Technical Solution:** Inject stream_options: {"include_usage": true} on OpenAI-compatible streaming requests when absent; parse final SSE chunk usage inside the streaming task; record actual prompt_tokens and completion_tokens into Prometheus metrics and CachedPayload upon stream completion; emit honest X-Loom-Cost-Saved-Usd: pending (or trailer / post-stream metric) rather than fabricating savings from max_tokens.
- **Alternatives Considered:** Keep max_tokens guess in response header (scientifically dishonest and corrupts financial dashboards).
- **Expected Impact:** Eliminates order-of-magnitude financial reporting inaccuracies on streaming workloads.
- **Risks & Trade-offs:** HTTP response headers are sent before stream EOF, so exact streamed USD must live in Prometheus/OTel/usage chunk/trailers while pre-stream header explicitly marks estimated/pending or omits inflated numbers.
- **Measurable Acceptance Criteria:**
  - Streaming completion with max_tokens=4096 producing 10 tokens records completion_tokens=10 (not 4096) in metrics and CachedPayload.
  - probe_6_stream_cost_inflation no longer reports inflated $0.061 savings.
- **Required Regression Tests / Benchmarks:** Integration test with mock-upstream SSE usage chunk verifying exact Prometheus cost delta and cached token count.
- **Definition of Done:** Accurate SSE usage extraction and post-stream cost reconciliation merged and tested.

### LOOM-COST-002: Separate measured billing spend from counterfactual savings, including cached input, reasoning, retry, and router costs
- **Category:** `LOOM-COST` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-COST-001`, `LOOM-PROVIDER-002`
- **Current Problem:** Loom only emits counterfactual cost_saved_usd relative to an assumed frontier baseline; it does not track actual provider spend, cached input read/write pricing, reasoning/thinking tokens, retry/failover waste, cancellation savings, or decision-plane compute/API overhead.
- **Evidence:** `rust/loom-proxy/src/config.rs:39-44, 64-85`; `rust/loom-proxy/src/metrics.rs:93-97`; `Unit economics sensitivity analysis in BENCHMARK_BASELINE.md`
- **Proposed Technical Solution:** Implement a 5-component CostLedger per request: actual_upstream_usd (using input, cached_read, cached_write, output, reasoning_tokens from provider usage), retry_wasted_usd, decision_plane_usd (e.g., $0.10/1M for gemini-decision-1 or configured local compute amortization), net_counterfactual_saved_usd = max(0, baseline - (actual + retry + decision)), and cancellation_avoided_usd. Expose distinct Prometheus counters and headers.
- **Alternatives Considered:** Keep single optimistic cost_saved counter (misleads finance teams on workloads where router/retry/cache-write overhead erodes savings).
- **Expected Impact:** Produces audit-grade, CFO-defensible LLM unit economics.
- **Risks & Trade-offs:** Provider usage schemas differ for cached/reasoning tokens (OpenAI prompt_tokens_details.cached_tokens + completion_tokens_details.reasoning_tokens vs Anthropic cache_read_input_tokens); normalize in ProviderAdapter.
- **Measurable Acceptance Criteria:**
  - Measured actual spend reconciles within <1% of provider billing formulas across cached, uncached, reasoning, and retried requests.
  - Decision-plane costs are explicitly accounted for in net savings.
- **Required Regression Tests / Benchmarks:** Unit tests for OpenAI/Anthropic/Gemini cached & reasoning token math + retry waste accounting.
- **Definition of Done:** Multi-component CostLedger exposed in metrics, headers, and docs.

### LOOM-COST-003: Implement per-tenant cost attribution and real-time budget enforcement (alert, downgrade, hard cap)
- **Category:** `LOOM-COST` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M2` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-003`, `LOOM-COST-002`
- **Current Problem:** Loom cannot attribute spend by tenant, API key, or workload tag, and has no budget caps or automatic tier-downgrade policies when a tenant approaches spend limits.
- **Evidence:** `rust/loom-proxy/src/metrics.rs:93-97`; `rust/loom-proxy/src/proxy.rs:610-635`
- **Proposed Technical Solution:** Track per-tenant spend in atomic counters (synced periodically or atomically via Redis INCRBYFLOAT / integer micro-dollars); enforce configurable daily/monthly soft_limit (emit alert header/metric + auto-downgrade frontier->local_medium) and hard_limit (return HTTP 402/429 budget_exceeded).
- **Alternatives Considered:** Offline log aggregation only (cannot stop runaway agent loops in real time).
- **Expected Impact:** Prevents runaway LLM billing incidents and enables true multi-tenant cost governance.
- **Risks & Trade-offs:** Keep Prometheus tenant label cardinality bounded (avoid unbounded per-user labels; export high-cardinality attribution via OTel/structured billing events).
- **Measurable Acceptance Criteria:**
  - Tenant reaching soft_limit automatically downgrades auto-routed requests to cheaper tier with X-Loom-Budget-Action: downgraded.
  - Tenant reaching hard_limit receives HTTP 429 budget_exceeded cleanly.
- **Required Regression Tests / Benchmarks:** Integration tests for soft downgrade, hard cap enforcement, and concurrent micro-dollar atomic accounting.
- **Definition of Done:** Per-tenant budget tracker and enforcement policies merged and tested.

### LOOM-COST-004: Add accurate pre-flight BPE token estimation (tiktoken-rs) and break-even economics analyzer
- **Category:** `LOOM-COST` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-COST-002`
- **Current Problem:** estimate_prompt_tokens uses naive chars / 4 (types.rs:64-74), which misestimates non-English, JSON, and code prompts by 2–3x—breaking context-window enforcement and pre-flight budget checks.
- **Evidence:** `rust/loom-proxy/src/types.rs:64-74`; `rust/mock-upstream/src/sse.rs:35-44`
- **Proposed Technical Solution:** Integrate fast Rust BPE tokenization (tiktoken-rs / o200k_base & cl100k_base, loaded lazily once) for accurate pre-flight prompt token counting when enforcing context limits and budget reservations, plus ship a CLI unit-economics calculator showing exact break-even conditions vs. direct inference.
- **Alternatives Considered:** Keep chars/4 everywhere (too inaccurate for CJK/code context-window boundary decisions).
- **Expected Impact:** Prevents avoidable 400 context_length_exceeded errors and makes pre-flight budget reservations accurate.
- **Risks & Trade-offs:** BPE vocabulary adds ~2 MB to binary/RAM; gate behind default-on Cargo feature so minimal builds can opt out.
- **Measurable Acceptance Criteria:**
  - Token count for English, code, and CJK prompts matches OpenAI cl100k/o200k within exact BPE count (excluding chat framing +/- 5 tokens).
  - Tokenization overhead <0.3 ms for 4k-token prompt.
- **Required Regression Tests / Benchmarks:** Unit accuracy & latency benchmarks across English, Python code, JSON, and CJK payloads.
- **Definition of Done:** BPE pre-flight tokenizer and unit-economics CLI analyzer merged.

### LOOM-COST-005: Implement immutable structured billing event export sink (JSONL / OTLP / Webhook) for tenant chargeback
- **Category:** `LOOM-COST` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-COST-002`, `LOOM-COST-003`
- **Current Problem:** Prometheus counters reset on process restart and cannot safely carry high-cardinality `(request_id, tenant_id, api_key_id, model, workload_tag)` labels required for financial auditing and customer billing.
- **Evidence:** `rust/loom-proxy/src/metrics.rs:25-97`
- **Proposed Technical Solution:** Add an asynchronous, bounded-queue non-blocking billing sink exporting immutable per-request `BillingEvent` records (JSONL file rotation, OTLP log/span event, or batched HTTP webhook) containing exact `request_id`, `tenant_id`, `provider`, `model`, all token sub-counts (`cached_read`, `cached_write`, `reasoning`), `actual_usd`, `router_usd`, and `cache_status`.
- **Alternatives Considered:** Put `user_id`/`request_id` in Prometheus labels (causes catastrophic Prometheus TSDB cardinality OOM!).
- **Expected Impact:** Enables accurate enterprise chargeback and invoice reconciliation without polluting Prometheus cardinality.
- **Risks & Trade-offs:** Bounded async queue must drop/spill gracefully with a `loom_billing_events_dropped_total` metric rather than blocking inference.
- **Measurable Acceptance Criteria:**
  - Every completed request emits exactly one immutable JSONL/OTLP billing record asynchronously with <0.05 ms hot-path impact.
- **Required Regression Tests / Benchmarks:** Integration test validating billing event schema parity across cached, uncached, streamed, and failed-over requests.
- **Definition of Done:** Async billing event sink merged and documented.

## LOOM-EVAL (6 Tasks)

### LOOM-EVAL-001: Fix loom_eval under-routing metric definition, add escalation/calibration metrics, and net router cost
- **Category:** `LOOM-EVAL` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M0` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** loom_eval/runner.py:79-82 defines under_routing_rate_pct exclusively as (expected==frontier_reasoning AND pred==local_small), completely ignoring frontier->local_medium and local_medium->local_small under-routing! It also omits escalation rates, calibration ECE/Brier, and decision-plane compute/API costs.
- **Evidence:** `python/loom_eval/runner.py:79-86, 94, 102-129`; `Empirical audit: heuristic_only had 5 frontier->small AND 5 medium->small errors (10 total under-routes), half hidden by runner.py`
- **Proposed Technical Solution:** Report full confusion matrix, severe_under_route (2-tier drop: frontier->small), any_under_route (all pred < expected), over_route rate, Tier-1 acceptance / Tier-2 escalation breakdown, ECE & Brier score, and net_cost_per_1m including realistic decision-plane CPU/GPU/API costs.
- **Alternatives Considered:** Keep legacy metric only (hides silent quality degradation on medium->small and frontier->medium misroutes).
- **Expected Impact:** Prevents misleading evaluation numbers from steering routing research in the wrong direction.
- **Risks & Trade-offs:** New stricter metrics will make existing baseline numbers look more realistic/honest; document clearly in EXPERIMENTS_AND_BENCHMARKS.md.
- **Measurable Acceptance Criteria:**
  - eval_summary.json reports full 3x3 confusion matrix, severe_under_route_pct, strict_under_route_pct, escalation_rate_pct, ECE, and net_cost_per_1m_usd.
- **Required Regression Tests / Benchmarks:** Unit tests in python/tests/test_eval_metrics.py verifying exact metric calculations on synthetic predictions.
- **Definition of Done:** Fixed eval metrics merged and unit-tested.

### LOOM-EVAL-002: Expand evaluation datasets beyond circularly-leaked 120 prompts to public held-out benchmarks with 95% CIs
- **Category:** `LOOM-EVAL` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M5` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-EVAL-001`
- **Current Problem:** dataset.py contains only 120 synthetic English prompts where 25/30 frontier and 35/40 medium prompts directly mirror heuristics.py keywords (OOD accuracy drops to 33.3%), with no train/cal/test split, no confidence intervals, and only 10 trivial English injections.
- **Evidence:** `python/loom_eval/dataset.py:19-149`; `python/loom_brain/heuristics.py:12-80`; `Empirical audit: OOD accuracy 33.3%, 100% OOD frontier under-route`
- **Proposed Technical Solution:** Build reproducible dataset adapters in loom_eval supporting public routing & safety benchmarks (RouterBench, LLMRouterBench, GSM8K, HumanEval/MBPP, MT-Bench, MMLU-Pro, plus multilingual/obfuscated injection benchmarks BIPIA/TensorTrust/JailbreakBench) with stratified train/calibration/held-out-test splits, 1,000-resample bootstrap 95% CIs, and versioned JSON experiment manifests (keeping a clean zero-download offline mini-OOD smoke split in-repo).
- **Alternatives Considered:** Hand-write 500 more synthetic prompts (still risks author bias and lacks real model answer quality ground truth).
- **Expected Impact:** Elevates Loom's routing benchmarks to peer-reviewed scientific credibility.
- **Risks & Trade-offs:** Large external benchmark files must be downloaded on demand (cached, gitignored) to keep the git repo lightweight.
- **Measurable Acceptance Criteria:**
  - loom_eval supports at least RouterBench + in-repo un-leaked OOD split + multilingual adversarial safety set.
  - Every reported metric includes 95% bootstrap confidence intervals and experiment manifest (commit SHA, hardware, seed).
- **Required Regression Tests / Benchmarks:** Automated eval runner smoke test on offline OOD split + full RouterBench evaluation run.
- **Definition of Done:** Multi-benchmark evaluation framework with bootstrap CIs and manifests shipped.

### LOOM-EVAL-003: Evaluate downstream answer quality and Cost–Quality–Latency Pareto frontiers (AUQCC)
- **Category:** `LOOM-EVAL` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M5` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-EVAL-002`
- **Current Problem:** loom_eval currently measures only agreement with predetermined static tier labels—not whether the selected model actually answers the user's prompt accurately.
- **Evidence:** `python/loom_eval/runner.py:69-94`
- **Proposed Technical Solution:** Score routers against pre-recorded real-model outputs and quality scores from RouterBench/LLMRouterBench (exact-match for GSM8K/MMLU, pass@1 for HumanEval/MBPP, judge/win-rate for open-ended chat), sweeping routing thresholds to compute Cost–Quality–Latency Pareto frontiers, Area Under Quality–Cost Curve (AUQCC), and Quality-Adjusted Cost Savings at 95%/98%/99% frontier quality parity.
- **Alternatives Considered:** Call live LLM APIs for every eval run (prohibitively expensive and non-reproducible; pre-recorded benchmark score matrices like RouterBench enable $0 exact reproducibility!).
- **Expected Impact:** Proves scientifically whether Loom saves money while preserving actual downstream answer quality.
- **Risks & Trade-offs:** Cached model outputs age as newer frontier models launch; support plugging in custom model-score CSVs cleanly.
- **Measurable Acceptance Criteria:**
  - Generates reproducible Pareto frontier JSON/CSV + Markdown report comparing random, heuristic, Laya, ONNX Stage 1, Fast-First Cascade, and RouteLLM baselines.
- **Required Regression Tests / Benchmarks:** Unit tests for AUQCC/Pareto frontier computation + reproducible RouterBench evaluation artifact.
- **Definition of Done:** Downstream-quality Pareto evaluation shipped and baseline report committed.

### LOOM-EVAL-004: Rewrite data-plane benchmark harness (fix ThreadingHTTPServer bottleneck, add uncached/SSE/soak/full-system suites)
- **Category:** `LOOM-EVAL` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M5` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-REL-005`
- **Current Problem:** bench/run_load_test.py uses Python's HTTP/1.0 ThreadingHTTPServer for its mock brain (artificially causing Suite C's 272 RPS / 2.07s p99—our compiled Go brain proved loom-proxy actually hits 5,214 RPS / 22.97 ms p99 on 4 vCPUs!), uses slow Python httpx for Suite B, never benchmarks uncached proxy throughput, streaming SSE TTFT/ITL, cold-to-warm cache curves, realistic prompt sizes, full-system RSS/CPU, or soak stability.
- **Evidence:** `bench/run_load_test.py:60-103, 165-214`; `bench/results/oha_chaos_failover.json:8, 21 (272 RPS, 2068ms p99) vs our Linux 4-vCPU Go benchmark (5214 RPS, 22.97ms p99)`
- **Proposed Technical Solution:** Replace the Python HTTP/1.0 stub and httpx loop with a compiled Rust/Go keep-alive load generator + fast mock-brain mode; add distinct, clearly labeled suites: (A) Cached L1/L2 peak, (B) Uncached JSON pass-through, (C) Streaming SSE TTFT & ITL under concurrency, (D) Zipf cold->warm cache ramp with realistic 128B–32KB prompts & multi-turn threads, (E) Chaos v2 reliability suite, (F) End-to-end with real ONNX/Laya control plane, and (G) 1-hour soak test tracking full-system RSS/FDs/p99.9.
- **Alternatives Considered:** Keep Python run_load_test.py with uvicorn stub (still slower than compiled Rust/Go harness and lacks SSE/TTFT/soak coverage).
- **Expected Impact:** Produces honest, generator-unbottlenecked, publication-grade systems benchmarks.
- **Risks & Trade-offs:** Long soak tests should run on-demand / nightly rather than per-PR CI.
- **Measurable Acceptance Criteria:**
  - Harness clearly separates cached vs uncached vs SSE vs real-brain suites with hardware telemetry.
  - Zero Python GIL or HTTP/1.0 client bottleneck in any data-plane suite.
  - Records RSS & CPU across proxy + Redis + brain processes.
- **Required Regression Tests / Benchmarks:** Smoke run of all new suites in <60s on 4 vCPUs + documented full-scale reproduction commands.
- **Definition of Done:** New benchmark suite merged, documented, and baseline artifacts generated cleanly.

### LOOM-EVAL-005: Run authorized live gemini-decision-1, GPU Laya, ONNX Student, and RouteLLM head-to-head study
- **Category:** `LOOM-EVAL` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M5` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `blocked_needs_external_resources` | **Execution Status:** `not_started`
- **External Resources:** GPU=`True`, External APIs=`True`, Paid Infra=`True` (Requires user-authorized GEMINI_API_KEY and optional 1x T4/L4 GPU for Laya CUDA benchmark.)
- **Dependencies:** `LOOM-SEC-002`, `LOOM-ML-002`, `LOOM-EVAL-003`, `LOOM-ML-005`
- **Current Problem:** gemini_decision_1_only has never been evaluated (SKIPPED), GPU Laya latency is unmeasured (only CPU 502–13,063 ms exists), and Loom has never been benchmarked head-to-head against RouteLLM or NeMo Switchyard baselines.
- **Evidence:** `bench/results/eval_summary.json:57-71`; `docs/EXPERIMENTS_AND_BENCHMARKS.md:104-111`
- **Proposed Technical Solution:** Once authorized with a GEMINI_API_KEY and GPU host, run fixed GeminiDecisionEngine alongside CUDA Laya, INT8 ONNX student, and RouteLLM matrix-factorization/BERT routers on held-out RouterBench + multimodal + adversarial safety sets, recording real latency, API cost ($0.10/1M for gemini-decision-1), and Pareto frontiers.
- **Alternatives Considered:** Extrapolate GPU/Gemini numbers from vendor blogs (unacceptable—never fabricate or extrapolate unmeasured claims).
- **Expected Impact:** Closes the single largest unverified claim in Loom's architecture and provides empirical proof of Tier 2 ROI.
- **Risks & Trade-offs:** Incurs modest external API spend (~$0.50–$5.00 depending on eval size) and requires user approval + GPU access.
- **Measurable Acceptance Criteria:**
  - Reproducible JSON/CSV report with live gemini-decision-1 accuracy, multimodal accuracy, injection recall/FPR, p50/p95/p99 latency, and measured API cost.
- **Required Regression Tests / Benchmarks:** Full head-to-head experiment logged with commit SHA, API model snapshot, and GPU hardware profile.
- **Definition of Done:** Authorized live study completed and published in docs/EXPERIMENTS_AND_BENCHMARKS.md.

### LOOM-EVAL-006: Add automated CI performance and routing-quality regression gates
- **Category:** `LOOM-EVAL` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M5` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-EVAL-001`, `LOOM-EVAL-004`, `LOOM-REL-005`
- **Current Problem:** .github/workflows/ci.yml runs unit tests and lints, but has zero automated performance regression checks (proxy overhead/RSS) and zero routing-quality / prompt-injection regression gates—allowing regressions like the broken `cascade` threshold or `0%` prefix hits to merge silently.
- **Evidence:** `.github/workflows/ci.yml:1-72`
- **Proposed Technical Solution:** Add a fast (<60s) zero-key `eval-and-perf-gate` CI job running: (1) offline OOD routing & multilingual injection guard suite asserting minimum F1/recall/FPR thresholds, (2) Chaos v2 streaming/failover invariants, and (3) scaled cached/uncached/SSE smoke benchmark asserting zero memory leak and bounded p99 regression.
- **Alternatives Considered:** Run benchmarks manually before releases only (regressions accumulate undetected across PRs).
- **Expected Impact:** Locks in performance, security, and routing quality permanently across all future PRs.
- **Risks & Trade-offs:** Shared GitHub Actions runners have noisy CPU variance—gate strict functional/accuracy/RSS/drop invariants hard, and use generous tolerance (e.g. 2x ceiling) for absolute CI latency.
- **Measurable Acceptance Criteria:**
  - PR introducing a prompt-injection regression, OOD accuracy drop, partial-SSE cache bug, or HalfOpen probe leak automatically fails CI.
- **Required Regression Tests / Benchmarks:** Dry-run CI job verifying intentional bug injection fails the gate.
- **Definition of Done:** Automated CI quality, security, and chaos regression gate active in `.github/workflows/ci.yml`.

## LOOM-UI (5 Tasks)

### LOOM-UI-001: Eliminate silent live-vs-static metric mixing and broken artifact references in Astryx console
- **Category:** `LOOM-UI` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M6` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** OverviewView & BenchmarksView hardcode static Phase 5 laptop numbers; MonitoringView:85 silently displays a fake "71.2%" cache hit rate even when connected to a live proxy with 0 requests; PlaygroundView initializes with fake DEFAULT_RESULT and references non-existent bench/results/phase4_e2e_verification.log.
- **Evidence:** `frontend/src/views/MonitoringView.tsx:85, 181, 195-201, 211, 225`; `frontend/src/views/OverviewView.tsx:244-300`; `frontend/src/views/PlaygroundView.tsx:26-48, 342`; `frontend/src/data/benchmarks.ts:246`
- **Proposed Technical Solution:** Strictly separate Live Runtime Telemetry (showing honest 0 / empty states when live proxy has 0 requests, and explicit 'Offline — connect proxy' banner when disconnected) from Archived Reference Benchmarks (labeled clearly with commit SHA + hardware profile). Remove the broken phase4_e2e_verification.log reference.
- **Alternatives Considered:** Remove static benchmark tab completely (keep it clearly labeled as 'Reference Benchmarks' so offline evaluators can still inspect reproducible artifacts).
- **Expected Impact:** Restores operator trust by ensuring dashboard numbers never silently impersonate live production telemetry.
- **Risks & Trade-offs:** Preserve existing Meta Astryx Neutral design language and 25/25 astryx doctor compliance.
- **Measurable Acceptance Criteria:**
  - Live proxy with 0 requests displays 0 requests and '—' (not 71.2%) for cache hit ratio.
  - Offline mode displays explicit empty/disconnected states instead of blending fake numbers with live headers.
  - npx astryx doctor passes with 0 warnings/errors.
- **Required Regression Tests / Benchmarks:** Frontend Vitest/RTL unit tests covering live-empty, live-active, and offline states; npx astryx doctor.
- **Definition of Done:** Truthful live/offline/empty states shipped while keeping Astryx design intact.

### LOOM-UI-002: Add live proxy introspection APIs, auto-refresh, incremental SSE playground streaming, and routing explainability
- **Category:** `LOOM-UI` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-UI-001`, `LOOM-PROVIDER-001`, `LOOM-SEC-003`
- **Current Problem:** App.tsx polls health/metrics only once on mount; loomApi.ts:211-212 buffers SSE responses via await res.text() instead of streaming tokens incrementally; loom-proxy has no read-only introspection endpoint for active policy/providers/recent traces, so OverviewView hardcodes TIER_POLICIES and PlaygroundView cannot show confidence, class probabilities, or escalation reason.
- **Evidence:** `frontend/src/App.tsx:83-85`; `frontend/src/api/loomApi.ts:211-251`; `frontend/src/views/OverviewView.tsx:82-85, 415`
- **Proposed Technical Solution:** 1) Expose authenticated read-only /admin/policy (redacted), /admin/providers/health, and bounded in-memory /admin/traces ring buffer on loom-proxy, plus optional X-Loom-Decision-Confidence / X-Loom-Escalation-Reason headers. 2) Stream SSE via ReadableStream + TextDecoder incrementally in PlaygroundView with live TTFT/token counter and a 'Send Superseding Request (Test 499)' action. 3) Add configurable auto-poll interval (5s/15s/paused) in App.tsx.
- **Alternatives Considered:** Direct browser scraping of Prometheus HTTP API (exposes Prometheus port and lacks per-request decision trace explainability).
- **Expected Impact:** Transforms the Astryx console from a static showcase into a genuinely useful operations and debugging workbench.
- **Risks & Trade-offs:** In-memory trace ring buffer must cap size (e.g. 200 entries) and redact/omit raw prompt bodies by default to prevent PII leaks.
- **Measurable Acceptance Criteria:**
  - Playground streams SSE tokens live as chunks arrive (first token renders immediately, not buffered to EOF).
  - Overview renders live provider/tier policy directly from /admin/policy.
  - Each trace displays tier, confidence, escalation reason, failover hops, cache status, and actual vs saved USD.
- **Required Regression Tests / Benchmarks:** API integration tests for /admin/* endpoints + frontend streaming unit test + astryx doctor.
- **Definition of Done:** Live introspection APIs and streaming/explainability console features merged.

### LOOM-UI-003: Package console for production deployment (Nginx container, Vite chunk splitting, auth, safe admin controls)
- **Category:** `LOOM-UI` | **Priority:** `P2` | **Type:** `confirmed_defect` | **Milestone:** `M6` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-UI-002`, `LOOM-SEC-006`
- **Current Problem:** frontend relies strictly on Vite dev-server /api/* proxy rules (no production Dockerfile/Nginx reverse proxy, absent from docker-compose.yml), bundles 1,617 kB (506 kB gzip) into a single JS chunk, has no console authentication, and allows one-click unconfirmed chaos profile switching.
- **Evidence:** `frontend/vite.config.ts:9-26`; `npm run build output: dist/assets/index-*.js 1,617.41 kB (506.19 kB gzip)`; `frontend/src/views/MonitoringView.tsx:87-100, 301-309`
- **Proposed Technical Solution:** Add multi-stage frontend/Dockerfile (Node build -> non-root Nginx serving static bundle + configurable reverse proxy to loom-proxy/loom-brain), add React.lazy route-level chunk splitting + Recharts manualChunk split, support Bearer API-key login session for admin endpoints, and add confirmation dialogs + disabled state when mock-upstream is absent in production.
- **Alternatives Considered:** Embed static UI assets inside loom-proxy Rust binary (couples Node build toolchain into Rust binary size and security surface).
- **Expected Impact:** Enables secure production deployment of the console with fast initial page load.
- **Risks & Trade-offs:** Keep frontend as an optional Compose profile (`--profile ui`) so minimal headless deployments stay lean.
- **Measurable Acceptance Criteria:**
  - Initial JS chunk <500 kB minified via lazy view splitting.
  - Production Docker image builds cleanly, runs non-root, and proxies authenticated API calls.
  - Chaos profile switching requires explicit confirmation and hides cleanly when mock-upstream is not enabled.
- **Required Regression Tests / Benchmarks:** vite build chunk size verification, docker build test, accessibility keyboard/focus check.
- **Definition of Done:** Production console packaging, chunk splitting, and safe admin guards merged.

### LOOM-UI-004: Add provider health, cache analytics, cost/budget dashboards, and config schema validator to console
- **Category:** `LOOM-UI` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-UI-002`, `LOOM-COST-002`, `LOOM-CACHE-005`
- **Current Problem:** Console lacks visibility into multi-provider health/EWMA TTFT, L1 vs L2 vs prefix-affinity cache analytics, per-tenant budget utilization, model comparison, and dry-run routing_policy.yaml validation.
- **Evidence:** `frontend/src/views/OverviewView.tsx`; `frontend/src/views/MonitoringView.tsx`
- **Proposed Technical Solution:** Extend Monitoring & Overview tabs (preserving Astryx Neutral visual hierarchy) with Provider Pool Health table (circuit state, EWMA TTFT, rate-limit headroom), Cache Analytics panel (L1/L2 hit ratios, single-flight coalesced savings, prefix affinity), Measured Spend vs Net Savings breakdown, and a read-only/dry-run YAML policy validator backed by POST /admin/policy/validate.
- **Alternatives Considered:** Move all analytics exclusively to Grafana (Grafana excels at time-series, while the Astryx console excels at interactive policy validation, routing explainability, and provider health inspection).
- **Expected Impact:** Gives platform engineers full operational visibility into routing economics and provider health.
- **Risks & Trade-offs:** Avoid visual clutter—follow Astryx progressive disclosure and responsive grid patterns.
- **Measurable Acceptance Criteria:**
  - Operators can inspect provider health, L1/L2/prefix cache ratios, measured spend, and validate YAML configs before hot reload.
- **Required Regression Tests / Benchmarks:** Frontend component tests + npx astryx doctor + Playwright/a11y responsiveness check.
- **Definition of Done:** Provider, cache, cost, and config-validation UI views merged and verified.

### LOOM-UI-005: Add interactive Policy A/B Dry-Run & Multi-Tier Comparison mode to Astryx Playground
- **Category:** `LOOM-UI` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-UI-002`, `LOOM-ML-004`
- **Current Problem:** Operators tuning confidence thresholds, cascade policies, or candidate models cannot compare routing decisions or side-by-side tier outputs interactively from the console.
- **Evidence:** `frontend/src/views/PlaygroundView.tsx:183-332`
- **Proposed Technical Solution:** Add a 'Compare Tiers / Dry-Run Decision' mode in `PlaygroundView` backed by an authenticated `POST /admin/decide/explain` endpoint displaying Stage 0/1/2 scores, class probability bars, estimated cost across tiers, and optional side-by-side output comparison across 2 chosen tiers.
- **Alternatives Considered:** Force operators to run CLI `curl` loops to inspect routing explainability.
- **Expected Impact:** Makes Loom's routing intelligence transparent, debuggable, and compelling during developer evaluations.
- **Risks & Trade-offs:** Side-by-side live multi-tier execution multiplies token cost—require explicit opt-in toggle and show dry-run decision explainability by default ($0 upstream cost).
- **Measurable Acceptance Criteria:**
  - Dry-run mode displays exact Stage 0/1/2 probabilities, selected tier, and projected cost across all tiers with zero upstream spend.
  - Passes `npx astryx doctor` with 0 warnings.
- **Required Regression Tests / Benchmarks:** Frontend component tests + `/admin/decide/explain` API integration test.
- **Definition of Done:** Interactive dry-run explainability and tier comparison shipped in Astryx UI.

## LOOM-SDK (3 Tasks)

### LOOM-SDK-001: Decouple loom_sdk into a standalone lightweight PyPI package (<5 MB, zero ML dependencies)
- **Category:** `LOOM-SDK` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M6` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** python/pyproject.toml bundles loom_brain, loom_sdk, and loom_eval into a single package (loom-control-plane) requiring torch>=2.3, transformers>=4.48, laya, fastapi, uvicorn, and 4.58 GB of nvidia-* CUDA wheels—making pip/uv install of the thin HTTP client completely unusable for application developers.
- **Evidence:** `python/pyproject.toml:1-35`; `python/uv.lock audit: 4.58 GB nvidia-* + 7.16 GB torch wheels`
- **Proposed Technical Solution:** Convert python/ into a uv workspace with three cleanly separated packages: (1) python/packages/loom-sdk (dependencies: httpx + pydantic ONLY, <5 MB), (2) python/packages/loom-brain (with optional extras [cpu], [cuda], [onnx], [gemini]), and (3) python/packages/loom-eval.
- **Alternatives Considered:** Optional extras on one package (still conflates control-plane versioning and wheel metadata with client SDK).
- **Expected Impact:** Makes `pip install loom-sdk` install in <2 seconds with tiny footprint, unblocking real Python adoption.
- **Risks & Trade-offs:** Must update CI workflow and Dockerfiles to reference the workspace package paths cleanly.
- **Measurable Acceptance Criteria:**
  - Installing loom-sdk installs ONLY httpx, pydantic, and their tiny transitive deps (<15 MB total, zero torch/transformers/fastapi).
  - Existing `from loom_sdk import LoomClient, AsyncLoomClient` imports remain 100% backwards-compatible.
- **Required Regression Tests / Benchmarks:** Clean isolated venv install test asserting `torch` and `fastapi` are not installed + pytest test_sdk.py passing.
- **Definition of Done:** Standalone loom-sdk package built, wheel inspected, and CI updated.

### LOOM-SDK-002: Upgrade loom_sdk with auth, full OpenAI params, typed Loom errors, resilient SSE/usage parsing, and OpenAI SDK interop
- **Category:** `LOOM-SDK` | **Priority:** `P1` | **Type:** `proposed_feature` | **Milestone:** `M6` | **Complexity:** `M` | **Parallelizable:** `False`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SDK-001`, `LOOM-SEC-003`, `LOOM-RUST-001`
- **Current Problem:** loom_sdk/client.py lacks api_key/Bearer auth, omits tools/tool_choice/response_format/top_p/seed/kwargs, raises raw httpx.HTTPStatusError instead of typed Loom errors (400 policy_violation, 499 cancelled, 502 upstream_unavailable), drops SSE usage chunks, and crashes with unhandled json.JSONDecodeError on malformed SSE lines.
- **Evidence:** `python/loom_sdk/client.py:82-101, 106-283`
- **Proposed Technical Solution:** Add api_key (and LOOM_API_KEY env fallback), forward **extra_body (tools, tool_choice, response_format, seed, top_p, stop), parse Loom error envelopes into typed exceptions (LoomPolicyViolationError, LoomRequestCancelledError, LoomBudgetExceededError, LoomUpstreamError), harden SSE parser with usage + tool_calls delta support and graceful malformed-frame handling, add configurable retries on transient 502/503, and add official openai.OpenAI(base_url=...) drop-in interoperability tests + docs.
- **Alternatives Considered:** Deprecate loom_sdk entirely in favor of openai SDK (keep thin loom_sdk because typed X-Loom-* header parsing and session-cancellation helpers add real value alongside openai SDK compatibility).
- **Expected Impact:** Production-grade Python DX for both native LoomClient and existing OpenAI SDK codebases.
- **Risks & Trade-offs:** Never auto-retry non-idempotent streaming calls after chunks are yielded.
- **Measurable Acceptance Criteria:**
  - Typed exceptions raised cleanly on 400 policy_violation, 401 auth, 429 rate/budget, 499 cancelled, and 502 upstream_unavailable.
  - SSE streaming surfaces tool_call deltas and final usage without crashing on keepalive comments or malformed lines.
  - Integration test confirms official `openai` Python client works end-to-end against loom-proxy.
- **Required Regression Tests / Benchmarks:** Expanded respx + live integration tests in tests/test_sdk.py covering all error types, tools, usage, and OpenAI SDK compat.
- **Definition of Done:** Hardened loom_sdk and OpenAI SDK compatibility suite passing CI.

### LOOM-SDK-003: Provide zero-dependency OpenAI JS/TS integration guide and evaluate demand-gated TypeScript SDK helper
- **Category:** `LOOM-SDK` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M7` | **Complexity:** `XS` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-PROVIDER-005`, `LOOM-SEC-003`
- **Current Problem:** JavaScript/TypeScript developers lack documented integration patterns for using Loom with the official `openai` npm SDK and parsing `X-Loom-*` receipt headers.
- **Evidence:** `README.md:128-134 (Python SDK only)`
- **Proposed Technical Solution:** Publish a verified TypeScript/Node integration guide demonstrating `new OpenAI({ baseURL, apiKey }).chat.completions.create(...).withResponse()` to read all `X-Loom-*` headers with zero custom SDK lock-in; defer publishing a standalone `@loom/sdk` npm package unless verified community demand justifies ongoing maintenance.
- **Alternatives Considered:** Immediately build and maintain Go, Java, Ruby, and TS SDKs (premature maintenance drag when OpenAI SDKs already exist in every language).
- **Expected Impact:** Unblocks TypeScript/Node adoption immediately with minimal maintenance surface.
- **Risks & Trade-offs:** None.
- **Measurable Acceptance Criteria:**
  - Verified runnable TypeScript example using official `openai` SDK reading X-Loom-* headers documented in docs/.
- **Required Regression Tests / Benchmarks:** Automated smoke script verifying TypeScript OpenAI SDK call against loom-proxy.
- **Definition of Done:** Verified TS/OpenAI SDK guide added to documentation.

## LOOM-INFRA (5 Tasks)

### LOOM-INFRA-001: Split CPU-only vs CUDA Python Docker builds and optimize Rust multi-stage builds with cargo-chef
- **Category:** `LOOM-INFRA` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M6` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-012`, `LOOM-SDK-001`
- **Current Problem:** python/Dockerfile runs `uv sync --frozen --no-dev` against a lockfile containing 4.58 GB of nvidia-* CUDA 13 wheels even when LOOM_DEVICE=cpu, creating bloated multi-GB images and slow builds; Rust Dockerfiles recompile all crates from scratch on any source edit (no cargo-chef) and install unnecessary libssl-dev.
- **Evidence:** `python/Dockerfile:14, 17`; `python/uv.lock audit: 15 nvidia_* packages (4.58 GB) + torch (7.16 GB)`; `rust/loom-proxy/Dockerfile:1-15, rust/mock-upstream/Dockerfile:1-15`
- **Proposed Technical Solution:** Configure explicit uv PyTorch CPU vs CUDA index sources (`--extra cpu` / `--extra cuda` / `--extra onnx`), ship lean `python/Dockerfile.cpu` (<800 MB with ONNX or CPU torch) alongside optional `python/Dockerfile.gpu`, and adopt `cargo-chef` + distroless/slim non-root runtime for Rust images (<30 MB runtime image).
- **Alternatives Considered:** Single fat CUDA image for everyone (penalizes every local laptop, CI runner, and CPU cluster with 4+ GB wasted pull/RAM).
- **Expected Impact:** Slashes Docker image size by >70%, cuts CI docker-build time dramatically, and speeds container cold starts.
- **Risks & Trade-offs:** Maintain lockfile checks for both CPU and GPU extras in CI.
- **Measurable Acceptance Criteria:**
  - loom-proxy runtime Docker image <35 MB.
  - CPU loom-brain Docker image contains zero nvidia-* CUDA libraries and is <1.2 GB (or <300 MB in ONNX-only mode).
  - Docker Compose zero-key quickstart still boots with 1 command.
- **Required Regression Tests / Benchmarks:** docker build size/time measurement + Compose zero-key end-to-end boot test.
- **Definition of Done:** Lean CPU/GPU Python and cargo-chef Rust Dockerfiles merged and passing CI.

### LOOM-INFRA-002: Integrate OpenTelemetry GenAI distributed tracing, /readyz probes, and fix Grafana datasource UID
- **Category:** `LOOM-INFRA` | **Priority:** `P1` | **Type:** `confirmed_defect` | **Milestone:** `M6` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-RUST-007`
- **Current Problem:** Loom has no distributed tracing (no W3C traceparent propagation across proxy -> brain -> upstream, no OpenTelemetry GenAI gen_ai.* attributes); loom-proxy lacks a /readyz probe distinguishing liveness from readiness/draining; deploy/grafana/provisioning/datasources/prometheus.yml omits explicit `uid: Prometheus` referenced by loom_overview.json:15.
- **Evidence:** `deploy/grafana/provisioning/datasources/prometheus.yml:1-10 vs deploy/grafana/provisioning/dashboards/loom_overview.json:15`; `rust/loom-proxy/src/lib.rs:18-22 (no /readyz)`; `rust/loom-proxy/src/main.rs:9-14 (plain text fmt tracing only, no JSON/OTLP)`
- **Proposed Technical Solution:** Add optional OTLP export (`LOOM_OTEL_ENDPOINT`) in Rust (`tracing-opentelemetry`) and Python (`opentelemetry-instrumentation-fastapi`) propagating W3C `traceparent` with OpenTelemetry GenAI semantic conventions (`gen_ai.system`, `gen_ai.request.model`, `gen_ai.usage.*`, `loom.routing.*`); add JSON log toggle (`LOOM_LOG_FORMAT=json`), add `/readyz` to loom-proxy, and set explicit `uid: Prometheus` in Grafana provisioning.
- **Alternatives Considered:** Custom trace DB inside Loom (unnecessary—OTLP integrates natively with Jaeger, Tempo, Honeycomb, Datadog, Phoenix).
- **Expected Impact:** Enables end-to-end latency debugging across proxy, Redis, control plane, and LLM providers in production.
- **Risks & Trade-offs:** Keep OTel exporter strictly opt-in (zero runtime overhead when LOOM_OTEL_ENDPOINT is unset) and never put raw prompts in trace spans by default.
- **Measurable Acceptance Criteria:**
  - Single request trace links loom-proxy -> loom_brain -> upstream spans with shared trace_id.
  - Grafana dashboard binds cleanly via explicit uid: Prometheus on fresh volume boot.
  - /readyz returns 200 when healthy and 503 during shutdown or critical dependency failure.
- **Required Regression Tests / Benchmarks:** Integration test asserting traceparent propagation header to brain and upstream; Grafana Compose verification.
- **Definition of Done:** Opt-in OTel GenAI tracing, /readyz probe, and Grafana UID fix merged.

### LOOM-INFRA-003: Create production Kubernetes Helm chart with independent plane scaling and Redis HA topology docs
- **Category:** `LOOM-INFRA` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M7` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-INFRA-001`, `LOOM-INFRA-002`, `LOOM-SEC-009`
- **Current Problem:** Only local Docker Compose exists; production operators lack Kubernetes manifests for independently scaling Rust data plane vs. Python/GPU control plane, configuring HPAs, PDBs, resource limits, ExternalSecrets, or Redis Sentinel/Cluster HA.
- **Evidence:** `deploy/docker-compose.yml:1-109`; `docs/DEPLOYMENT.md:1-78`
- **Proposed Technical Solution:** Add `deploy/helm/loom/` chart supporting independent `loom-proxy` (CPU HPA) and optional `loom-brain` (CPU/GPU HPA + nodeSelector/tolerations) deployments, PodDisruptionBudgets, NetworkPolicies, Secret/ExternalSecret references, liveness/readiness probes, ServiceMonitor, and Redis Sentinel/Cluster connection guidance—while keeping Kubernetes strictly optional.
- **Alternatives Considered:** Make Kubernetes the primary dev path (rejected—must preserve zero-key Compose & bare-metal dev simplicity).
- **Expected Impact:** Enables clean cloud-native adoption in production K8s clusters without forcing K8s on local users.
- **Risks & Trade-offs:** Must lint chart with `helm lint` / `kubeconform` in CI so templates never rot.
- **Measurable Acceptance Criteria:**
  - `helm lint` and `helm template` pass across default CPU, GPU-brain, and embedded-ONNX (no brain) profiles.
  - Resource requests/limits and non-root securityContext set on every container.
- **Required Regression Tests / Benchmarks:** CI helm lint + schema validation across 3 values profiles.
- **Definition of Done:** Helm chart and Redis HA deployment runbook merged and CI-validated.

### LOOM-INFRA-004: Define production SLOs, Prometheus alerting rules, metric cardinality guardrails, and signed release automation
- **Category:** `LOOM-INFRA` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M7` | **Complexity:** `M` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-SEC-009`, `LOOM-INFRA-002`
- **Current Problem:** No Prometheus alerting rules, no SLO burn-rate definitions, no automated GitHub release workflow (multi-arch binaries/images, Cosign signatures, SBOMs), and future label additions risk metric cardinality blowup.
- **Evidence:** `deploy/prometheus/prometheus.yml:1-10`; `.github/workflows/ci.yml:1-72`
- **Proposed Technical Solution:** Add `deploy/prometheus/alerts.yml` (circuit-breaker open, failover spike, brain degradation, Redis error rate, p99 overhead SLO burn, budget saturation), enforce bounded allowlisted Prometheus label sets in metrics.rs, and add `.github/workflows/release.yml` building multi-arch (amd64/arm64) binaries & Docker images with SLSA provenance, Cosign signing, and CycloneDX SBOMs.
- **Alternatives Considered:** Manual ad-hoc tag releases (error-prone and lacks verifiable provenance).
- **Expected Impact:** Provides turnkey operational alerting and verifiable release artifacts for enterprise adopters.
- **Risks & Trade-offs:** Alert thresholds must avoid noisy false alarms during low-volume dev runs.
- **Measurable Acceptance Criteria:**
  - `promtool check rules deploy/prometheus/alerts.yml` passes cleanly.
  - Tagging a release builds signed multi-arch artifacts + SBOMs automatically.
- **Required Regression Tests / Benchmarks:** promtool validation in CI + dry-run release workflow test.
- **Definition of Done:** Alerts, SLO docs, cardinality tests, and release workflow merged.

### LOOM-INFRA-005: Author production operational runbooks and automated disaster-recovery failover drills
- **Category:** `LOOM-INFRA` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M7` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `confirmed_static_audit` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-INFRA-004`, `LOOM-SEC-010`, `LOOM-RUST-011`
- **Current Problem:** docs/DEPLOYMENT.md covers initial boot only; operators lack concrete runbooks and repeatable failure drills for Redis crashes, loom_brain OOMs, correlated provider outages, bad hot-config rollbacks, and secret compromises.
- **Evidence:** `docs/DEPLOYMENT.md:1-78`
- **Proposed Technical Solution:** Create `docs/RUNBOOKS.md` plus a repeatable `scripts/dr_drill.sh` Docker Compose drill that kills Redis, kills `loom_brain`, injects 100% primary-tier faults, revokes a test API key, and verifies alerting/degradation/recovery invariants automatically.
- **Alternatives Considered:** Rely on brief README bullet points (insufficient for on-call SRE adoption).
- **Expected Impact:** Makes Loom operationally battle-tested and ready for serious production SRE teams.
- **Risks & Trade-offs:** Keep drills runnable in zero-key offline Docker Compose mode.
- **Measurable Acceptance Criteria:**
  - `scripts/dr_drill.sh` executes all 5 failure/recovery drills end-to-end with zero manual intervention and clean exit code 0.
- **Required Regression Tests / Benchmarks:** Automated execution of `scripts/dr_drill.sh` against Compose stack.
- **Definition of Done:** Production runbooks and executable DR drill script merged and verified.

## LOOM-OSS (2 Tasks)

### LOOM-OSS-001: Add root MIT LICENSE file, remove tracked build artifact tsconfig.tsbuildinfo, and fix documentation drift
- **Category:** `LOOM-OSS` | **Priority:** `P0` | **Type:** `confirmed_defect` | **Milestone:** `M0` | **Complexity:** `XS` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** None
- **Current Problem:** README.md:12 links to LICENSE (MIT) and Cargo.toml declares MIT, but NO LICENSE file exists in the repo root (GitHub API reports licenseInfo: null!). frontend/tsconfig.tsbuildinfo is tracked in git; docs/TESTING_STRATEGY.md references missing bench/results/phase4_e2e_verification.log and lists 3 CI jobs instead of 4; README/EXPERIMENTS_AND_BENCHMARKS overstate cascade accuracy, lock-free DashMap, and general zero-drop guarantees.
- **Evidence:** `ls LICENSE* -> No such file or directory; gh repo view -> licenseInfo: null`; `frontend/tsconfig.tsbuildinfo committed in git`; `docs/TESTING_STRATEGY.md:29, 39`; `README.md:12, 27, 197-202, docs/EXPERIMENTS_AND_BENCHMARKS.md:113`
- **Proposed Technical Solution:** Add standard MIT `LICENSE` at repo root, `git rm` `frontend/tsconfig.tsbuildinfo` and add `*.tsbuildinfo` to `.gitignore`, fix `TESTING_STRATEGY.md`, and add honest scope/caveat disclosures to `README.md` and `EXPERIMENTS_AND_BENCHMARKS.md` until M1/M3 fixes supersede old benchmark artifacts.
- **Alternatives Considered:** Wait until v1.0 to add LICENSE (legally blocks any organization from using or contributing to the repo today!).
- **Expected Impact:** Immediately resolves legal adoption blocker and establishes scientific candor in documentation.
- **Risks & Trade-offs:** Requires user confirmation of copyright holder line in MIT LICENSE.
- **Measurable Acceptance Criteria:**
  - Root `LICENSE` file exists and README license link resolves.
  - `tsconfig.tsbuildinfo` untracked and gitignored.
  - All broken doc links/references fixed and benchmark scope caveats stated accurately.
- **Required Regression Tests / Benchmarks:** Markdown link checker + `git status` check after `npm run build`.
- **Definition of Done:** LICENSE added, build artifact removed, and documentation accurately reconciled.

### LOOM-OSS-002: Add OSS contributor workflows, security disclosure policy, changelog, and reproducible benchmark verification
- **Category:** `LOOM-OSS` | **Priority:** `P2` | **Type:** `proposed_feature` | **Milestone:** `M7` | **Complexity:** `S` | **Parallelizable:** `True`
- **Confidence / Verification:** `high` / `empirically_reproduced` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-OSS-001`, `LOOM-EVAL-004`
- **Current Problem:** Repository has blank GitHub description, zero topics, no CONTRIBUTING.md, no root SECURITY.md (responsible disclosure), no CHANGELOG.md, and no issue/PR templates.
- **Evidence:** `gh repo view yuno7777/loom -> description: "", issues: 0, PRs: 0`; `Directory listing of repo root`
- **Proposed Technical Solution:** Add `CONTRIBUTING.md`, root `SECURITY.md` (vulnerability reporting SLA + supported versions), `CHANGELOG.md` (Keep a Changelog), `.github/ISSUE_TEMPLATE/` (bug, provider request, benchmark report), `.github/PULL_REQUEST_TEMPLATE.md`, and a documented one-command `make bench-verify` script for independent third-party verification.
- **Alternatives Considered:** Skip community files until adoption arrives (missing SECURITY.md and templates actively discourage enterprise evaluation and external PRs).
- **Expected Impact:** Reduces contributor friction and raises institutional trust for open-source adoption.
- **Risks & Trade-offs:** None.
- **Measurable Acceptance Criteria:**
  - All standard GitHub Community Standards checks pass 100%.
  - External contributor can boot zero-key stack and run tests following CONTRIBUTING.md in <5 minutes.
- **Required Regression Tests / Benchmarks:** Fresh-clone dry run of CONTRIBUTING.md quickstart instructions.
- **Definition of Done:** Community governance and contributor docs merged.

## LOOM-RES (5 Tasks)

### LOOM-RES-001: Research: Adaptive conformal cascading with distribution-free under-routing risk bounds under shift
- **Category:** `LOOM-RES` | **Priority:** `P3` | **Type:** `research_hypothesis` | **Milestone:** `M8` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `medium` / `research_hypothesis` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-ML-007`, `LOOM-EVAL-003`
- **Current Problem:** Static routing confidence thresholds fail silently when production traffic shifts across domains (e.g., from factual QA to coding/agentic math), causing sudden spikes in severe under-routing.
- **Evidence:** `planning/RESEARCH_ROADMAP.md (Hypothesis H2)`; `RouteNLP (arXiv:2604.23577) & AdaptNC (NeurIPS 2026)`
- **Proposed Technical Solution:** Implement Adaptive Conformal Inference (ACI) over asymmetric cost-weighted nonconformity scores so the router dynamically adjusts its abstention/escalation threshold online using sliding-window sampled audit feedback to guarantee long-run under-routing violation rate <= alpha under domain shift.
- **Alternatives Considered:** Periodic manual recalibration (slow and reactive to sudden workload shifts).
- **Expected Impact:** Provides provable statistical safety guarantees on routing quality—a genuine research differentiator absent from all competing gateways.
- **Risks & Trade-offs:** Requires a low-rate feedback/audit stream (e.g. 2–5% shadow frontier evaluations) to update conformal quantiles online.
- **Measurable Acceptance Criteria:**
  - Under simulated QA -> Code -> Math domain shift on RouterBench/LLMRouterBench, empirical severe under-routing remains within alpha +/- 0.02 while saving >=45% spend.
- **Required Regression Tests / Benchmarks:** Domain-shift replay experiment with 95% CIs comparing static threshold vs split conformal vs online ACI.
- **Definition of Done:** Reproducible experiment, paper-quality ablation report, and opt-in ACI router module shipped.

### LOOM-RES-002: Research: Online contextual-bandit routing (LinUCB / Digital-Twin model state) from implicit production feedback
- **Category:** `LOOM-RES` | **Priority:** `P3` | **Type:** `research_hypothesis` | **Milestone:** `M8` | **Complexity:** `XL` | **Parallelizable:** `True`
- **Confidence / Verification:** `medium` / `research_hypothesis` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-ML-005`, `LOOM-EVAL-003`
- **Current Problem:** Supervised routers (including Laya and RouteLLM) lock to a fixed set of models and require offline retraining whenever a new model releases or an existing provider silently changes model quality.
- **Evidence:** `planning/RESEARCH_ROADMAP.md (Hypothesis H5)`; `Digital-Twin Contextual Bandit (OpenReview 2026) & Online Multi-LLM Selection (arXiv:2506.17670)`
- **Proposed Technical Solution:** Build a contextual-bandit layer (LinUCB / Thompson Sampling over Stage 1 prompt embeddings + time-decayed per-model capability posteriors) updated online from zero-cost implicit feedback signals (tool JSON validity, immediate user retry/re-prompt, session cancellation, latency SLO hit, optional explicit user thumbs/sampled judge) with a quality-floor safety guard.
- **Alternatives Considered:** Retrain supervised router offline every month (high ops burden and slow response to new model launches).
- **Expected Impact:** Allows Loom to onboard brand-new models zero-shot and adapt automatically to real-world quality drift.
- **Risks & Trade-offs:** Implicit signals (like retries) are noisy; requires careful reward shaping and bounded exploration epsilon to protect user UX.
- **Measurable Acceptance Criteria:**
  - Simulated onboarding of a new mid-tier model converges within 2,000 queries to within 3% of oracle AUQCC without offline retraining.
- **Required Regression Tests / Benchmarks:** Streaming bandit replay benchmark on LLMRouterBench with simulated model addition and silent quality regression.
- **Definition of Done:** Reproducible bandit simulation + opt-in shadow/online bandit controller shipped.

### LOOM-RES-003: Research: Speculative small-model escalation cascade (AutoMix-style verifier)
- **Category:** `LOOM-RES` | **Priority:** `P3` | **Type:** `research_hypothesis` | **Milestone:** `M8` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `medium` / `research_hypothesis` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-EVAL-003`, `LOOM-PROVIDER-002`
- **Current Problem:** Pre-generation routing must guess difficulty from the prompt alone; some prompts appear simple on the surface yet trigger subtle reasoning failures on small models.
- **Evidence:** `planning/RESEARCH_ROADMAP.md (Section 2)`; `AutoMix (NeurIPS 2024) & NVIDIA NeMo Switchyard escalation router (2026)`
- **Proposed Technical Solution:** Explore opt-in speculative cascade mode for non-streaming / batch / agent-tool workflows: invoke fast local_small first, score the candidate answer with a lightweight verifier (logprob entropy, JSON/code/syntax verifier, or tiny verifier model), and escalate to frontier_reasoning only when verification confidence fails—bounding worst-case cost via POMDP/threshold optimization.
- **Alternatives Considered:** Pre-generation routing only (remains default for latency-sensitive interactive SSE streaming!).
- **Expected Impact:** Unlocks higher quality parity on deceptive reasoning/coding prompts in batch and background agent workloads.
- **Risks & Trade-offs:** Adds small-model generation latency and double-inference cost on escalated queries; strictly opt-in for non-streaming/batch workloads.
- **Measurable Acceptance Criteria:**
  - Demonstrates positive net Pareto gain over pre-generation routing alone on GSM8K/HumanEval batch evaluation (counting small-model + verifier cost).
- **Required Regression Tests / Benchmarks:** Head-to-head batch quality/cost/latency ablation vs pre-generation Fast-First routing.
- **Definition of Done:** Experimental verifier cascade evaluated with honest positive/negative result documentation.

### LOOM-RES-004: Research: Joint multi-objective optimization across Quality, Cost, Latency SLOs, and KV-Cache Affinity
- **Category:** `LOOM-RES` | **Priority:** `P3` | **Type:** `research_hypothesis` | **Milestone:** `M8` | **Complexity:** `L` | **Parallelizable:** `True`
- **Confidence / Verification:** `medium` / `research_hypothesis` | **Execution Status:** `not_started`
- **External Resources:** GPU=`False`, External APIs=`False`, Paid Infra=`False` (Zero-key CPU only)
- **Dependencies:** `LOOM-CACHE-006`, `LOOM-CACHE-007`, `LOOM-COST-002`
- **Current Problem:** Model selection and KV-cache/prompt-cache affinity are currently decoupled; switching model tiers mid-conversation can forfeit a 90% cached-input read discount (and pay a 1.25x cache write penalty) or trigger a cold GPU prefill miss, making a 'cheaper' model actually slower and more expensive.
- **Evidence:** `planning/RESEARCH_ROADMAP.md (Hypothesis H4)`; `OpenRouter Sticky Prompt Caching (2026) & llm-d prefix-aware routing`
- **Proposed Technical Solution:** Formulate joint utility maximization U(model, replica | x) incorporating predicted quality Q(m|x), prefix-warmth-adjusted expected token cost (accounting for cache read discount vs cache write surcharge), and predicted TTFT (accounting for KV-cache hit vs cold prefill), solved in <100 µs inside loom-proxy over candidate (tier, replica) pairs.
- **Alternatives Considered:** Decoupled tier selection followed by replica routing (suboptimal on long-context multi-turn agent loops).
- **Expected Impact:** 15–35% lower total spend and 30–60% lower TTFT on long-context multi-turn agent traffic compared to cache-blind routing.
- **Risks & Trade-offs:** Requires accurate tracking of prefix TTLs and provider cache-write pricing multipliers.
- **Measurable Acceptance Criteria:**
  - Multi-turn agent simulation demonstrates >=15% lower total cost (including cache write fees) and >=25% lower TTFT vs cache-blind routing at equal quality.
- **Required Regression Tests / Benchmarks:** Multi-turn agent trace replay against Chaos v2 KV-cost model and optional live vLLM/SGLang pool.
- **Definition of Done:** Joint utility optimizer implemented, evaluated on multi-turn benchmarks, and documented.

### LOOM-RES-005: Research: Knowledge distillation of gemini-decision-1 + Laya 421M into a <30M multilingual INT8 ONNX student
- **Category:** `LOOM-RES` | **Priority:** `P3` | **Type:** `research_hypothesis` | **Milestone:** `M8` | **Complexity:** `XL` | **Parallelizable:** `True`
- **Confidence / Verification:** `medium` / `research_hypothesis` | **Execution Status:** `not_started`
- **External Resources:** GPU=`True`, External APIs=`True`, Paid Infra=`False` (Training requires ~1 hr on 1x T4/L4 GPU and optional authorized teacher labeling pass; resulting INT8 ONNX model runs zero-key on CPU.)
- **Dependencies:** `LOOM-ML-005`, `LOOM-EVAL-002`, `LOOM-SEC-002`
- **Current Problem:** Laya 421M is 10x too heavy for low-latency CPU routing (1,680 ms p95) and English-only in its default checkpoint, while calling gemini-decision-1 on 100% of misses adds network RTT and requires an API key.
- **Evidence:** `planning/RESEARCH_ROADMAP.md (Hypothesis H3)`; `bench/results/eval_summary.json:41-55`
- **Proposed Technical Solution:** Build a reproducible distillation pipeline training a <30M-parameter multilingual encoder (e.g., MiniLM/mDeBERTa-xsmall/ModernBERT-tiny) on soft teacher probability distributions from gemini-decision-1 + Laya (KL loss + asymmetric under-routing cost matrix + strictly proper scoring rule), export to INT8 ONNX (<35 MB), and release openly under MIT/Apache-2.0 for zero-key in-proxy Rust execution.
- **Alternatives Considered:** Keep using 421M Laya on CPU (unacceptable 2s latency) or rely solely on heuristics (33.3% OOD accuracy).
- **Expected Impact:** Gives Loom a flagship, ultra-fast (<3 ms CPU), multilingual, zero-key default router embedded directly in Rust.
- **Risks & Trade-offs:** Requires teacher labeling pass (authorized Gemini key or open teacher) and ~1 GPU-hour for training; inference is pure zero-key CPU.
- **Measurable Acceptance Criteria:**
  - Distilled INT8 ONNX model <40 MB, CPU p95 <5 ms on 4 cores, within 2% AUQCC of teacher on held-out multilingual & OOD benchmarks.
- **Required Regression Tests / Benchmarks:** Full distillation training/eval notebook + held-out RouterBench/OOD/latency benchmark report.
- **Definition of Done:** Reproducible distillation scripts, quantized weights card, and eval benchmarks published.

