# Changelog

All notable changes to Loom are documented in this file. The format adheres to [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.4.0 / 0.5.0] - 2026-12-28

### Added
- **Wave 1 — Operational Closure & Modularization (`LOOM-V4-001`..`003`):**
  - Hardened `.github/workflows/release.yml` with portable Linux/macOS SHA-256 checksums, native ARM64 Linux (`ubuntu-24.04-arm`), standalone Python `loom-sdk` sdist/wheel publishing, and tag-gated GHCR container pushes.
  - Closed the live proxy→brain online feedback loop (`RouterClient::emit_feedback` with 64-permit semaphore & 0 ms hot-path overhead), exposed `GET /admin/research/stats`, and added the live Online Research Controllers cockpit to the Astryx Console.
  - Decomposed the monolithic `proxy.rs` into modular `rust/loom-proxy/src/proxy/{mod,state,admin,openai_compat,chat}.rs`.
- **Wave 2 — Multi-Cloud Streaming, Guardrailed MCP, OTLP & Redis TLS/HA (`LOOM-V4-004`..`008`):**
  - Added incremental SSE translation (`ProviderStreamTranslator`) for Anthropic `/v1/messages`, Google Gemini / Vertex AI (`:streamGenerateContent?alt=sse`), and pure-Rust AWS Bedrock ConverseStream binary EventStream (`application/vnd.amazon.eventstream` + SigV4) → canonical OpenAI SSE, plus explicit model/tier pinning with edge safety intact.
  - Upgraded `POST /v1/responses` for incremental SSE streaming and added the **Guardrailed MCP Tool Gateway** (`POST /v1/mcp/tools/list`, `POST /v1/mcp/tools/call`) with SSRF validation, tenant/tool allowlists, indirect prompt-injection quarantine, and secret redaction.
  - Added native async-batched OTLP/HTTP GenAI span export (`LOOM_OTLP_ENDPOINT`) in both Rust and Python, Prometheus `CardinalityGuard` (`__overflow__` cap), `rediss://` TLS + Sentinel/Cluster topology config + single-RTT atomic Lua sliding-window distributed rate limiting, and offline wire-contract verification for all 8 provider adapters (`python -m loom_eval.provider_contracts`).
- **Wave 3 — Enterprise Control-Plane Persistence, Helm Hardening & Multi-Language SDKs (`LOOM-V4-009`..`011`):**
  - Hardened the Helm chart (`deploy/helm/loom/` v0.4.0) with dual PDBs, NetworkPolicies, Prometheus Operator `ServiceMonitor`, and Service labels, plus CI `helm lint` + `helm template` validation.
  - Added optional SQLite WAL control-plane persistence (`LOOM_STATE_DB_PATH`) durably storing SHA-256 virtual API keys, revocations, YAML policy revision history (`GET /admin/policy/history`), and audit events across restarts, plus redacted `GET /admin/keys` and Console Key Governance UI.
  - Shipped zero-dependency TypeScript/JavaScript **`@loom-gateway/sdk`** (`sdk-ts/`), fixed standalone `loom-sdk` sdist→wheel builds via `sdk/hatch_build.py` (6.7 KB wheel), and added `cargo-deny` + Helm/SDK CI gates.
- **Wave 4 — Research Runtime Breakthroughs (`LOOM-V4-012`..`014`):**
  - Upgraded Rust's embedded 12.6 KB INT8 neural student to lock-free `ArcSwap` global + `DashMap` per-tenant live hot-swapping (`GET/POST /admin/router/weights`) paired with the `python -m loom_eval.distill_cli` JSONL self-distillation pipeline.
  - Graduated the **Joint Multi-Objective Primal-Dual Lagrangian SLA Router** (`LagrangianDualRouter`, `LOOM_ENABLE_LAGRANGIAN=true`) into live `loom_brain` routing and closed-loop feedback adaptation.
  - Implemented **Production Speculative Small-Model Cascade** (`speculative_cascade` policy & `X-Loom-Speculative: true`) in Rust with deterministic draft verification (`DRAFT_ACCEPTED` / `ESCALATED`) and honest draft spend tracking in `X-Loom-Retry-Wasted-Usd` & `loom_retry_wasted_usd_total`.

## [0.2.0] - 2026-12-27

### Added
- **Production Rust Data Plane (M0–M1):** Lock-free `AtomicU64` sliding-window circuit breakers with drop-safe half-open probe guards, token-bucket retry budgets, tenant-scoped session cancellation, streaming SSE UTF-8 & mid-stream error integrity, graceful SIGTERM draining (`/readyz`), body-size (413) & concurrency shedding (503), and per-provider HTTP/2 connection pools.
- **Multi-Provider & Enterprise Cloud Gateway (M2, M7):** Native adapters for OpenAI-compatible endpoints, Anthropic `/v1/messages`, Google Gemini, Azure OpenAI (`api-key`), AWS Bedrock Converse API (pure-Rust SigV4 signer), and Google Vertex AI; P2C + EWMA TTFT load balancing, capability & context-window enforcement, `/v1/models`, `/v1/embeddings`, `/v1/responses`, and virtual API key lifecycle (`/admin/keys/revoke`, `/admin/keys/rotate`, `/admin/audit`).
- **Fast-First Calibrated Routing & Safety Overhaul (M3):** Sub-millisecond INT8 quantized Stage-1 router (`95.33%` OOD accuracy, `0.0%` severe under-routing, `0.89 ms` CPU p95), temperature-scaled conformal escalation, multilingual/obfuscated prompt-injection detector (`100.0%` recall, `0.0%` benign FPR), routing cache, shadow mode, and optional zero-hop embedded Rust router (`LOOM_EMBEDDED_ROUTER=true`).
- **Two-Tier Caching & GPU Efficiency (M4):** In-process L1 TinyLFU (`moka`) + 1-RTT pipelined LZ4-compressed Redis L2 + 64-way single-flight coalescing + hierarchical multi-turn prefix caching + provider-native prompt caching + bounded-load HRW consistent-hash KV-cache affinity + active vLLM/SGLang/Ollama GPU saturation probing + multi-turn trajectory escalation with hysteresis.
- **Scientific Evaluation & Chaos v2 (M5):** Seeded deterministic Chaos v2 simulator, un-leaked 150-prompt OOD benchmark + 40-prompt multilingual safety set + RouterBench adapter + 1,000-resample 95% bootstrap CIs + Cost–Quality–Latency AUQCC Pareto harness + compiled Go keep-alive load generator + automated CI regression gate.
- **Governance, SDK, Observability & Console (M6–M7):** Zero-downtime `ArcSwap` YAML hot reload (`POST /admin/reload`, `SIGHUP`), O(1) tenant cache purge (`POST /admin/cache/purge`), egress PII/secret redaction + indirect `role="tool"` prompt-injection quarantine, immutable JSONL billing sink, BPE token estimator, unit-economics break-even CLI, standalone `<5 MB` `loom-sdk`, lean CPU vs GPU Docker builds, W3C `traceparent` + OTel GenAI logs, Kubernetes Helm chart, Prometheus SLO alerts, CycloneDX SBOM generator, SRE runbooks, DR failover drill, and live Astryx Operations Console with Dry-Run cost explainability.

### Security
- Constant-time API key authentication with per-tenant cache namespace isolation, strict SSRF protection, optional cache-header privacy mode, custom CA/mTLS support, internal proxy↔brain shared-secret auth (`X-Loom-Internal-Token`), and optional Redis-backed cross-replica revocation sync.

## [0.1.0] - Initial Baseline
- Initial Rust Axum proxy, mock-upstream, Laya 421M Python cascade, Redis BLAKE3 cache, and Astryx UI snapshot.
