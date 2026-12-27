# Loom Milestone-Based Execution Plan

**Audit Commit SHA:** `2a69a333e0912cd8d2e6d6691bfe7683634a1984` (`main`)  
**Total Tasks Mapped:** 94 deduplicated tasks across 13 categories (`P0: 19`, `P1: 38`, `P2: 30`, `P3: 7`; 38 confirmed defects, 49 proposed features, 7 research hypotheses).

---

## 1. Milestone Sequence Revisions (Evidence-Driven Adjustments)

Based on empirical findings, we make three deliberate sequencing adjustments to the provisional roadmap:
1. **Promote Security & Cache Correctness Defects into M0/M1 Immediately:** Because `probe_1`–`probe_6` empirically reproduced tool-call stripping, `401` cache poisoning, prompt-injection cache bypass, truncated SSE caching, and live `gemini-decision-1` schema breakage, **no new routing or provider features should ship until M0/M1 closes all 19 P0 defects** (note: `LOOM-ML-001` closes P0 cascade degeneracy at the entry of M3).
2. **Pull Eval Metric Fix (`LOOM-EVAL-001`) Ahead of Routing Intelligence V2 (M3):** You cannot optimize routing intelligence in M3 while `runner.py` ignores `frontier -> local_medium` under-routing and evaluates on a circularly leaked 120-prompt dataset. Therefore `LOOM-EVAL-001` lands in M0/M3 entry, while full public benchmark expansion (`M5`) runs in parallel with M3/M4.
3. **Allow M2 (Providers) and M3 (Fast-First Routing) Partial Parallelism:** Once M1 stabilizes the Rust data plane and schema, Provider Adapters (`M2`) and Control-Plane Calibration/ONNX Distillation (`M3`) execute concurrently on separate workstreams before converging in M4 (KV-Aware Caching) and M5 (Scientific Evaluation).

---

## 2. Detailed Milestone Plan

### Milestone 0: Correctness, Security Triage & Baseline Verification (Week 1)
**Goal:** Eliminate repository/governance defects, lock reproducible regression harnesses for all reproduced P0 bugs, and fix broken contract tests before modifying architecture.
- **Tasks (6):**
  - `LOOM-OSS-001` (P0): Add root MIT `LICENSE`, remove `frontend/tsconfig.tsbuildinfo`, fix doc drift & benchmark qualification notes.
  - `LOOM-RUST-004` (P0): Fix UTF-8 corruption in `expand_env_vars` (`config.rs:168`).
  - `LOOM-SEC-002` (P0): Fix `GeminiDecisionEngine` `ChoiceQuestion` (`criteria`) and `NoulAnswer.noul` parsing + real-type contract tests.
  - `LOOM-ML-002` (P0): Fix multimodal payload stripping in `GeminiDecisionEngine._build_input`.
  - `LOOM-EVAL-001` (P0): Fix `loom_eval` under-routing definition (`frontier->medium`, `medium->small`), add escalation rate & calibration ECE/Brier metrics.
  - `LOOM-SEC-005` (P0): Gate `X-Loom-Test-Force-Low-Confidence` & `X-Mock-Force-*` behind `LOOM_ALLOW_TEST_HOOKS` (default `false` in prod).
- **Exit Gate:** All existing Rust/Python/Frontend CI passes + new regression tests prove every reproduced bug fails before fix and passes after fix; `LICENSE` recognized by GitHub.

### Milestone 1: Production Rust Data Plane, Streaming & Cache Safety (Weeks 2–4)
**Goal:** Harden `loom-proxy` into a memory-safe, leak-free, cancellation-safe, multi-tenant-isolated HTTP/SSE data plane.
- **Tasks (22 — 12 in M1a, 10 in M1b):**
  - **M1a — P0 Correctness & Security (12):** `LOOM-RUST-001`, `LOOM-RUST-002`, `LOOM-RUST-003`, `LOOM-SEC-001`, `LOOM-SEC-003`, `LOOM-SEC-004`, `LOOM-SEC-006`, `LOOM-CACHE-001`, `LOOM-CACHE-002`, `LOOM-REL-001`, `LOOM-REL-002`, `LOOM-COST-001`.
  - **M1b — P1 Concurrency, Reliability & Performance (10):** `LOOM-RUST-005`, `LOOM-RUST-006`, `LOOM-RUST-007`, `LOOM-RUST-008`, `LOOM-RUST-009`, `LOOM-RUST-010`, `LOOM-RUST-015` (OpenAI error envelope & `X-Request-Id` spans), `LOOM-REL-003`, `LOOM-REL-004`, `LOOM-REL-006` (slow-consumer SSE write timeout).
- **Exit Gate:** Zero P0 defects remaining in Rust data plane; all 6 empirical probes from `audit_repro_bench.py` pass negatively (bug eliminated); slow-consumer Slowloris and cancellation tests pass cleanly.

### Milestone 2: Real Inference Provider Gateway & Accurate Economics (Weeks 5–7)
**Goal:** Evolve Loom from a mock-only demo into a real multi-provider inference gateway supporting both cloud APIs and local engines while keeping zero-key mock mode first-class.
- **Tasks (12):** `LOOM-PROVIDER-001`, `LOOM-PROVIDER-002`, `LOOM-PROVIDER-003`, `LOOM-PROVIDER-004`, `LOOM-PROVIDER-005`, `LOOM-PROVIDER-006`, `LOOM-PROVIDER-007`, `LOOM-COST-002`, `LOOM-COST-003`, `LOOM-SEC-008`, `LOOM-SEC-010` (API key rotation/revocation/audit log), `LOOM-RUST-014` (isolated per-provider HTTP pools).
- **Exit Gate:** Drop-in OpenAI Python & TypeScript SDKs execute streaming chat, tool calling, structured JSON outputs, and automatic cross-provider failover across local Ollama/vLLM and mocked/authorized OpenAI/Anthropic/Gemini endpoints with exact token/cost reconciliation.

### Milestone 3: Routing Intelligence V2 & Edge Safety (Weeks 5–8, Parallel with M2)
**Goal:** Eliminate the 2-second CPU Laya bottleneck and cascade degeneracy; deliver sub-15 ms CPU routing with calibrated confidence, shadow evaluation, and hardened untrusted-role injection screening.
- **Tasks (9):** `LOOM-ML-001` (P0), `LOOM-ML-003`, `LOOM-SEC-007`, `LOOM-ML-004`, `LOOM-ML-005`, `LOOM-ML-006`, `LOOM-ML-007`, `LOOM-ML-008`, `LOOM-ML-009` (zero-latency shadow/canary routing).
- **Exit Gate:** Blended CPU routing decision p95 `<15 ms` (100× faster than baseline `2,061 ms`); OOD accuracy `>=85%`; adversarial injection evasion reduced from `91.7%` to `<15%` with `<1%` benign false-positive rate on defensive system prompts.

### Milestone 4: Advanced Caching & Inference Compute Efficiency (Weeks 8–9)
**Goal:** Turn Loom's caching from a single-tier exact store + broken prefix counter into a multi-tier, compressed, stampede-proof, KV-cache-aware acceleration layer.
- **Tasks (8):** `LOOM-CACHE-003`, `LOOM-CACHE-004`, `LOOM-CACHE-005`, `LOOM-CACHE-006`, `LOOM-CACHE-007`, `LOOM-CACHE-009` (LZ4 compression & Cache-Control), `LOOM-PROVIDER-008` (vLLM/SGLang/Ollama live model & GPU queue probing), `LOOM-ML-010` (multi-turn trajectory hysteresis).
- **Exit Gate:** Suite B Zipf prefix hit rate rises from `0.0%` to `>80%`; 256-way cache stampede produces `1` upstream call; LZ4 cuts Redis RAM >=60%; vLLM queue saturation shifts load cleanly.

### Milestone 5: Research-Grade Benchmarking & Scientific Evaluation (Weeks 9–11)
**Goal:** Establish independently reproducible, statistically rigorous evaluation of both data-plane systems performance and downstream LLM answer quality, locked into CI gates.
- **Tasks (6):** `LOOM-REL-005`, `LOOM-EVAL-002`, `LOOM-EVAL-003`, `LOOM-EVAL-004`, `LOOM-EVAL-005`, `LOOM-EVAL-006` (automated CI perf & routing-quality regression gates).
- **Exit Gate:** Complete reproducible benchmark matrix published with hardware telemetry, 95% CIs, and automated CI regression gates.

### Milestone 6: Production Operations, Console, SDK & Cloud-Native Infra (Weeks 11–13)
**Goal:** Deliver polished developer experience, truthful live operations console, lightweight SDK, billing exports, and enterprise-grade observability/deployment.
- **Tasks (15):** `LOOM-SDK-001`, `LOOM-SDK-002`, `LOOM-UI-001`, `LOOM-UI-002`, `LOOM-UI-003`, `LOOM-UI-004`, `LOOM-UI-005` (interactive A/B policy dry-run & tier comparison), `LOOM-INFRA-001`, `LOOM-INFRA-002`, `LOOM-RUST-011`, `LOOM-RUST-012`, `LOOM-COST-004`, `LOOM-COST-005` (immutable JSONL/OTLP billing sink), `LOOM-CACHE-010` (O(1) epoch cache purge & side-channel privacy), `LOOM-SEC-011` (egress secret/PII redaction & tool-output indirect injection defense).
- **Exit Gate:** `pip install loom-sdk` installs `<5 MB`; CPU `loom-brain` Docker image drops CUDA bloat; end-to-end OTel traces and billing events verified cleanly.

### Milestone 7: Competitive Open-Source Release (Weeks 14–15)
**Goal:** Ship `v0.2.0` / `v1.0.0-rc1` with supply-chain trust, enterprise cloud adapters, TLS/mTLS, multi-replica readiness, DR drills, and contributor velocity.
- **Tasks (9):** `LOOM-RUST-013`, `LOOM-SEC-009`, `LOOM-SEC-012` (TLS/mTLS & internal service auth), `LOOM-PROVIDER-009` (Azure OpenAI / AWS Bedrock / Vertex AI), `LOOM-INFRA-003`, `LOOM-INFRA-004`, `LOOM-INFRA-005` (SRE runbooks & executable DR drills), `LOOM-SDK-003`, `LOOM-OSS-002`.
- **Exit Gate:** Signed multi-arch release artifacts + CycloneDX SBOMs published; zero High/Critical CVEs; DR drills pass 100%.

### Milestone 8: Advanced Research Frontier (Weeks 16+)
**Goal:** Establish Loom as the premier open research platform for adaptive inference routing, tail hedging, and KV-aware optimization.
- **Tasks (7 — All P3 Research):** `LOOM-RES-005`, `LOOM-RES-001`, `LOOM-RES-004`, `LOOM-RES-002`, `LOOM-RES-003`, `LOOM-CACHE-008`, `LOOM-REL-007` (budget-bounded hedged requests).

---

## 3. Quick Wins (<1–2 Days Each, Maximum Signal)

1. `LOOM-OSS-001` — Add MIT `LICENSE` + clean `tsconfig.tsbuildinfo` + fix doc drift.
2. `LOOM-RUST-001` — Add `#[serde(default)]` + `#[serde(flatten)] extra` to `ChatMessage` (unblocks all tool-calling workloads immediately).
3. `LOOM-RUST-002` — Stop caching 4xx errors and stop forcing HTTP 200 on streaming errors.
4. `LOOM-RUST-004` — Fix UTF-8 `expand_env_vars` corruption.
5. `LOOM-SEC-002` + `LOOM-ML-002` — Fix `GeminiDecisionEngine` `criteria` + `.noul` + multimodal input blocks.
6. `LOOM-SEC-005` — Enforce `LOOM_ALLOW_TEST_HOOKS` in `loom-proxy` and default `false`.
7. `LOOM-EVAL-001` — Fix under-routing metric definition in `loom_eval/runner.py`.
8. `LOOM-SDK-001` — Split `loom_sdk` pyproject so users don't pull 4.58 GB of PyTorch/CUDA.

## 4. Explicitly Rejected or Deferred Proposals

| Candidate Idea | Disposition | Principal Engineering Rationale |
| :--- | :---: | :--- |
| **100+ bespoke provider adapters (LiteLLM parity)** | **Rejected** | Maintenance black hole; OpenAI-compatible + Anthropic + Gemini covers ~95% of real cloud and self-hosted inference traffic. |
| **Full MCP / Agent-to-Agent (A2A) proxy mesh** | **Deferred / Out of Scope** | `agentgateway` (Linux Foundation) and `Agent Router` own K8s MCP/A2A proxying. Dilutes Loom's inference-routing identity. |
| **Mandatory PostgreSQL / ClickHouse control DB** | **Rejected** | Destroys Loom's lightweight, zero-ops footprint. Keep core proxy stateless/Redis-only; use OTel/Prometheus/pluggable sinks for analytics. |
| **Unsafe Rust / Custom HTTP Parser / io_uring Rewrite** | **Rejected** | Speculative premature optimization. Real bottlenecks are `DashMap` write locks, prompt cloning, unpipelined Redis, and 2-second CPU Laya—not Axum/Hyper/Tokio. |
| **Default-On Vector Semantic Caching** | **Rejected (Opt-In P3 Only)** | High risk of silently returning wrong answers for code, math, dates, and numeric queries; exact cache + provider prompt caching + KV affinity deliver safer, higher ROI first. |
| **Multi-Language SDK Matrix (Go, Java, Ruby, C#)** | **Rejected** | Standard OpenAI SDKs in every language already work out-of-the-box once Loom is truly OpenAI-compatible (`/v1/chat/completions`, `/v1/models`, `tool_calls`, `usage`). |
