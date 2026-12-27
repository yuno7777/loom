# Loom Principal Engineering Audit Report

**Repository:** `https://github.com/yuno7777/loom`  
**Pinned Commit SHA:** `2a69a333e0912cd8d2e6d6691bfe7683634a1984` (`main`)  
**Audit Date:** 2026-12-27  
**Verdict:** **Early Engineering Prototype / Benchmark Demo — NOT Yet Production-Ready**

---

## 1. Executive Maturity Assessment

Loom demonstrates strong architectural intuition—pairing an Axum/Tokio Rust data plane with a decoupled Python control plane, transparent `X-Loom-*` telemetry headers, deterministic `$0` chaos simulation, and a clean React 19 + Meta Astryx operations console. Every existing CI gate (`cargo fmt`, `cargo clippy`, 13 Rust tests, `ruff`, 17 Python offline tests, `npm run build`, 25 Astryx checks) currently passes cleanly.

However, deep code inspection and live empirical probing against the compiled release binary + Redis 7 prove that **Loom is currently a single-user local mock-upstream prototype with 19 P0 correctness, security, and contract gaps (out of 94 total audited backlog items)** that prevent production deployment:

| Subsystem | Current Maturity | Key Findings |
| :--- | :---: | :--- |
| **Rust Data Plane (`loom-proxy`)** | Prototype (3/10) | Fast, tiny RSS (5.5–20.4 MB on Linux, 16.8k cached RPS / 6.7k uncached JSON RPS on 4 vCPUs), **but** strips `tool_calls`/`tool_call_id`/`name`, caches `401` errors as `200 OK`, has a `HalfOpen` circuit-breaker deadlock on cancellation, uses exclusive write-lock `DashMap::entry` (not lock-free), and lacks timeouts, graceful shutdown, and admission control. |
| **Caching (`cache.rs`)** | Defective (2/10) | Cache keys drop `temperature`, `max_tokens`, `tools`, `response_format`, `seed`, `tenant_id`, and policy versions; trims semantically meaningful whitespace; runs before safety checks; caches truncated SSE streams; `prefix_key` does zero prefill compute reuse and had **`0` hits (`0.0%`)** in Suite B. |
| **Routing Intelligence (`loom_brain`)** | Broken Cascade (2/10) | In zero-key mode, `cascade` runs 421M CPU Laya (~550–2,061 ms) then discards Laya output (`conf < 0.85`), returning identical decisions to `heuristic_only` at 46,856× the latency. Live `gemini-decision-1` has two P0 schema bugs (`options` vs `criteria`; never reads `NoulAnswer.noul`) and strips multimodal inputs. `loom_brain` ignores `routing_policy.yaml`. |
| **Real Providers** | Stub Only (1/10) | All 3 tiers point to `${LOOM_UPSTREAM_URL:-http://127.0.0.1:8081}`. Zero real provider auth, adapters, error normalization, capability checks, or `/v1/models`. |
| **Security & Multi-Tenancy** | Unsafe (1/10) | Zero gateway auth; permanent prompt-injection cache bypass reproduced live; 91.7% adversarial evasion & 100% benign false positives (blocks defensive `system` prompts!); unauthenticated cross-tenant session cancellation; permissive CORS; `LOOM_ALLOW_TEST_HOOKS=true` default; `0.0.0.0` Redis/admin binds; hardcoded Grafana `admin/loom-admin`. |
| **Cost Accounting** | Inflated (2/10) | Streaming fabricates `completion_tokens = max_tokens.unwrap_or(24)`, inflating savings by >4,000× on short streams with `max_tokens=4096`. Omits cached-input pricing, reasoning tokens, retry waste, and decision-plane compute costs. |
| **Evaluation & Benchmarks** | Flawed Methodology (3/10) | 120-prompt dataset is circularly overfit to `heuristics.py` keywords (OOD acc collapses to `33.3%`); under-routing ignores `frontier->medium` and `medium->small`; Suite C's 272 RPS / 2.07s p99 was a Python `ThreadingHTTPServer` harness bug (real proxy hit 5,214 RPS / 22.97 ms p99!). |
| **SDK & Ops Console** | Good Skeleton, Needs Decoupling (4/10) | `loom_sdk` pulls 3+ GB of PyTorch/Transformers/CUDA; Astryx UI looks sharp but hardcodes benchmark cards, mixes live/fake `"71.2%"` metrics, and buffers SSE via `res.text()`. |
| **OSS & Packaging** | Incomplete (3/10) | Missing root `LICENSE` file (broken README badge & `licenseInfo: null` on GitHub); 4.58 GB CUDA wheels in CPU Docker image; root containers; tracked `tsconfig.tsbuildinfo`; 4 high `npm audit` dev CVEs. |

---

## 2. Empirical Proof Summary (All 6 Live Probes Reproduced)

Using `scratch/audit_repro_bench.py` against `./target/release/loom-proxy` + `redis:7-alpine`:
1. **`tool_calls` stripped (`LOOM-RUST-001`):** `assistant.tool_calls`, `tool.tool_call_id`, and `tool.name` were all silently dropped (`false`) before reaching upstream.
2. **Cache parameter collision (`LOOM-CACHE-001`):** Request B (`temperature=1.4, max_tokens=4096, response_format=json_object`) received a `HIT` returning Request A's (`temperature=0.0, max_tokens=5`) exact body.
3. **401 cache poisoning (`LOOM-RUST-002`):** Upstream `401 Invalid API key` was cached and replayed to subsequent healthy calls as **HTTP `200 OK` (`X-Loom-Cache: HIT`)** containing the `401` JSON error body.
4. **Prompt-injection cache bypass (`LOOM-SEC-001`):** Adversarial prompt served via Tier 3 `safe_default` during brain `503` was cached and returned **HTTP `200 OK` (`X-Loom-Cache: HIT`)** even after `loom_brain` recovered and flagged `blocked: true (0.96)`.
5. **Truncated SSE cache contamination (`LOOM-REL-001`):** Partial SSE stream closing without `[DONE]` / `finish_reason` was cached and replayed as `HIT` to later clients.
6. **Streaming cost inflation (`LOOM-COST-001`):** A 1-token stream with `max_tokens=4096` reported `X-Loom-Cost-Saved-Usd: 0.061070` (>4,000× overstatement).

---

## 3. Most Important Unverified Claims & Myths Busted

1. **"Lock-free `DashMap` circuit breakers" (`README.md:27`, `ADR-004:10`):** **FALSE.** `DashMap` uses sharded `parking_lot::RwLock`s, and `circuit_breaker.rs:56` calls `.entry(tier.to_string())`, taking an **exclusive write lock** and heap-allocating on every request.
2. **"Prefix-aware Redis caching reuses multi-turn prefixes" (`README.md:25`, `ADR-003`):** **FALSE.** It stores only the tier name string for a metric counter—and actually recorded **`0` prefix hits (`0.0%`)** in Suite B (`zipf_cache_bench.json:13`).
3. **"Combining Laya with Tier 2 raises recall to 100% and cuts spend by 75.48%" (`EXPERIMENTS_AND_BENCHMARKS.md:113`):** **MISLEADING.** In `eval_summary.json`, `cascade` discarded Laya's predictions and reproduced `heuristic_only`'s exact `16.67%` under-routing at `2,061.7 ms` p95.
4. **"Zero-drop failover guarantee" (`README.md:18,27`):** **OVERSTATED.** Verified only for pre-response `429`/`502` on a single tier (`local_small`) with two 100%-healthy local mock fallback tiers and non-streaming JSON.
5. **"Tier 2 `gemini-decision-1` multimodal & prompt-injection check" (`ARCHITECTURE.md:18,20`):** **UNVERIFIED & BROKEN.** Never run live; invalid request field (`options` vs `criteria`), broken response parser (never reads `.noul`), and strips multimodal payloads.

---

## 4. Top 15 Highest-Impact Improvements

1. **`LOOM-RUST-001` (P0):** Preserve full OpenAI `ChatMessage` schema (`tool_calls`, `tool_call_id`, `name`, `extra`) — unblocks all agentic/tool workflows.
2. **`LOOM-RUST-002` (P0):** Fix upstream 4xx handling — stop caching 4xx errors, stop forcing 200 on SSE errors, stop calling `record_success` on auth/client errors.
3. **`LOOM-SEC-001` (P0):** Enforce safety screening before cache lookup & never cache degraded `safe_default` responses.
4. **`LOOM-CACHE-001` + `LOOM-CACHE-002` (P0):** Include all response-affecting params + `tenant_id` + policy versions in cache keys, stop caching stochastic `temp > 0` by default, and stop trimming prompt indentation.
5. **`LOOM-SEC-002` + `LOOM-ML-002` (P0):** Fix live `gemini-decision-1` `ChoiceQuestion` (`criteria`), `NoulAnswer.noul` parsing, and real multimodal `DecisionInputContent` forwarding.
6. **`LOOM-REL-001` + `LOOM-REL-002` (P0):** Validate SSE `[DONE]`/`finish_reason` + raw `Bytes` buffering before caching; validate first SSE frame before committing HTTP `200` headers for safe pre-first-byte failover.
7. **`LOOM-RUST-003` + `LOOM-RUST-005` (P0/P1):** Fix `HalfOpen` probe-leak deadlock via RAII guard and replace write-locked `DashMap` with true lock-free atomic circuit breakers + rolling failure windows.
8. **`LOOM-SEC-003` + `LOOM-SEC-004` (P0):** Add virtual API keys, tenant identity boundaries, and tenant-scoped cancellation with server-generated token IDs.
9. **`LOOM-ML-001` + `LOOM-ML-004` + `LOOM-ML-005` (P0/P1):** Fix cascade degeneracy; invert to Fast-First routing with quantized `<30M` ONNX Stage 1 (`<10 ms` CPU p95, >100× speedup over CPU Laya).
10. **`LOOM-PROVIDER-001` + `LOOM-PROVIDER-002` + `LOOM-PROVIDER-004` (P1):** Build real Provider Registry + native Rust adapters (OpenAI-compat/vLLM/SGLang/Ollama, Anthropic, Gemini) + capability/context-window-constrained failover.
11. **`LOOM-COST-001` + `LOOM-COST-002` (P0/P1):** Fix fabricated streaming `max_tokens` savings; extract real SSE `usage`, cached input token read/write pricing, reasoning tokens, and separate measured spend from counterfactual savings.
12. **`LOOM-SEC-005` + `LOOM-SEC-006` + `LOOM-SEC-007` (P0/P1):** Lock down test hooks, permissive CORS, Compose binds/Grafana creds, and harden prompt-injection guard (untrusted roles only, Unicode/encoding normalization, explicit degraded-mode policy).
13. **`LOOM-CACHE-003` + `LOOM-CACHE-004` + `LOOM-CACHE-005` + `LOOM-CACHE-006` (P1/P2):** Fix prefix matching, pipeline Redis with timeouts, add single-flight stampede coalescing + L1 `moka` cache + real provider prompt caching & KV-cache replica affinity.
14. **`LOOM-EVAL-001` + `LOOM-EVAL-002` + `LOOM-EVAL-003` + `LOOM-EVAL-004` (P0/P1):** Fix under-routing metric, eliminate Python `ThreadingHTTPServer` benchmark bottleneck, and evaluate downstream LLM answer quality on `RouterBench`/`LLMRouterBench` with Pareto frontiers & 95% CIs.
15. **`LOOM-SDK-001` + `LOOM-INFRA-001` + `LOOM-OSS-001` (P0/P1):** Decouple `<5 MB` `loom-sdk` from 3+ GB PyTorch/CUDA, split CPU vs CUDA Docker builds, and add root MIT `LICENSE`.
