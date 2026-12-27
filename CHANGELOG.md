# Changelog

All notable changes to Loom are documented in this file. The format adheres to [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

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
