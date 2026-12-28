# Loom

**Production-grade, research-backed OpenAI-compatible LLM inference gateway combining a 9.1 MB Rust data plane, two-tier L1/L2 BLAKE3 hierarchical caching, multi-provider & enterprise cloud adapters, Fast-First INT8 calibrated routing, and deterministic chaos testing.**

[![Loom CI](https://github.com/yuno7777/loom/actions/workflows/ci.yml/badge.svg)](https://github.com/yuno7777/loom/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Axum%200.8%20%2B%20Tokio-DEA584?style=flat&logo=rust&logoColor=black)](https://www.rust-lang.org)
[![Python 3.12](https://img.shields.io/badge/Python-3.12-3776AB?style=flat&logo=python&logoColor=white)](https://python.org)
[![React 19](https://img.shields.io/badge/React-19%20%2B%20Astryx-111827?style=flat&logo=react&logoColor=white)](https://react.dev)
[![Redis 7](https://img.shields.io/badge/Redis-7%20%2B%20TinyLFU%20%2B%20LZ4-DC382D?style=flat&logo=redis&logoColor=white)](https://redis.io)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Loom sits in front of cloud and self-hosted LLM endpoints as a drop-in OpenAI-compatible gateway (`/v1/chat/completions`, `/v1/embeddings`, `/v1/models`, `/v1/responses`). It runs **100% offline with zero API keys or GPUs** out of the box, while scaling cleanly to production multi-provider, multi-tenant deployments.

---

## Key Capabilities (v0.4.0 / v0.5.0)

- **Hardened Modular Rust Data Plane (`rust/loom-proxy`, ~19 MB RSS, modular `proxy/{mod,state,admin,openai_compat,chat}.rs`):**
  - Lock-free `AtomicU64` sliding-window circuit breakers with drop-safe half-open probe guards, token-bucket `RetryBudget` anti-retry-storm protection, opt-in budget-bounded hedged requests (`hedge_after_ms`), graceful `SIGTERM` draining (`/readyz`), body-size (413) & concurrency (503) admission control, and zero-downtime `ArcSwap` YAML hot reload (`POST /admin/reload`, `SIGHUP`).
  - **Multi-Cloud Native Streaming Translation (`sse.rs`):** Full incremental SSE translation for Anthropic `/v1/messages`, Google Gemini / Vertex AI (`:streamGenerateContent?alt=sse`), and pure-Rust **AWS Bedrock ConverseStream** binary EventStream (`application/vnd.amazon.eventstream` + SigV4) → canonical OpenAI SSE + `data: [DONE]`, plus incremental `POST /v1/responses` SSE streaming.
  - **Production Speculative Small-Model Cascade (`LOOM-V4-014`):** Opt-in `speculative_cascade` policy or `X-Loom-Speculative: true` tries cheap `local_small` drafts first, deterministically verifies length/confidence/JSON/code-fence integrity (`X-Loom-Speculative: DRAFT_ACCEPTED`), or transparently escalates (`ESCALATED`) while honestly recording draft spend in `X-Loom-Retry-Wasted-Usd` & `loom_retry_wasted_usd_total`.
  - **Per-Tenant Live INT8 Student Hot-Swapping (`LOOM-V4-012`):** Zero-Python-hop embedded 12.6 KB multilingual INT8 MLP (`student_weights.json`, 96.67% OOD accuracy, bit-exact FNV-1a Python↔Rust parity) upgraded with `ArcSwap` global + `DashMap` per-tenant live weight swapping (`POST/GET /admin/router/weights`) and the `python -m loom_eval.distill_cli` self-distillation pipeline.
- **Multi-Provider, Guardrailed MCP Gateway & Enterprise Cloud:**
  - Native adapters for OpenAI-compatible APIs (OpenAI, Groq, vLLM, SGLang, Ollama, llama.cpp), Anthropic, Google Gemini, Azure OpenAI, AWS Bedrock Converse (SigV4), and Google Vertex AI, backed by offline wire-contract verification (`python -m loom_eval.provider_contracts`).
  - **Guardrailed MCP Tool Gateway (`POST /v1/mcp/tools/list`, `POST /v1/mcp/tools/call`):** Enforces SSRF validation, per-tenant/tool allowlists, mandatory indirect prompt-injection screening, and egress secret redaction on external MCP tool outputs.
  - Power-of-Two-Choices (P2C) + EWMA TTFT load balancing, capability & context-window enforcement, explicit model/tier pinning with edge safety, active vLLM/SGLang/Ollama GPU saturation probing, and isolated per-provider HTTP/2 pools.
- **Two-Tier Caching, Redis TLS/HA & Distributed Lua Rate Limiting:**
  - In-process L1 TinyLFU (`moka`) + 1-RTT pipelined LZ4-compressed Redis L2 (`redis://` & `rediss://` TLS, Sentinel/Cluster topology config) with single-RTT atomic Lua sliding-window distributed RPM/TPM rate limiting (`check_distributed_rate_limit`), 64-way `SingleFlightGroup` coalescing (`COALESCED`), hierarchical multi-turn prefix caching, provider-native prompt caching, bounded-load HRW consistent-hash KV affinity, and instant O(1) per-tenant cache purge.
- **Closed-Loop Online Research Control Plane (`python/loom_brain`):**
  - Sub-millisecond INT8 quantized Stage-1 router (**95.33% OOD accuracy**, **0.0% severe under-routing**, **0.89–1.73 ms CPU p95**) with temperature-scaled conformal escalation, optional Laya 421M / `gemini-decision-1` escalation, shadow evaluation, and multi-turn trajectory hysteresis.
  - **Closed-Loop Proxy→Brain Feedback & Live Controllers:** Bounded non-blocking feedback emission (`POST /v1/feedback`, 0 ms hot-path latency) continuously updates Adaptive Conformal Inference (`LOOM_ENABLE_ACI=true`), LinUCB Contextual Bandit (`LOOM_ENABLE_BANDIT=true`), **Live Joint Primal-Dual Lagrangian SLA Router** (`LOOM_ENABLE_LAGRANGIAN=true`, `LOOM_TARGET_COST_USD`, `LOOM_TARGET_TTFT_MS`), and `GuardrailedSemanticCache`, observable via `GET /admin/research/stats` and the Astryx Console.
  - Multilingual/obfuscated prompt-injection defense (**100.0% recall**, **0.0% benign FPR**), degraded-mode `balanced_prod` Rust edge guard, optional egress PII/secret redaction, and indirect `role="tool"` injection quarantine.
- **Enterprise Persistence, Native OTLP Tracing, Security & FinOps:**
  - Optional zero-dependency **SQLite WAL control-plane persistence** (`LOOM_STATE_DB_PATH`) durably storing SHA-256 virtual API keys, revocations, YAML policy revision history (`GET /admin/policy/history`), and audit events across restarts (`GET /admin/keys`), alongside constant-time auth, strict SSRF protection, custom CA/mTLS, and internal `X-Loom-Internal-Token` proxy↔brain auth.
  - **Native Async-Batched OTLP/HTTP Tracing (`LOOM_OTLP_ENDPOINT`)** exporting OpenTelemetry GenAI semantic-convention spans (`gen_ai.*`, `loom.*`) from both `loom-proxy` and `loom_brain`, plus Prometheus `CardinalityGuard` (`__overflow__` cap) protecting TSDB memory under unbounded tenants.
- **Python & TypeScript SDKs, Live Astryx Console & Cloud-Native Ops:**
  - Standalone zero-ML Python `loom-sdk` (`sdk/pyproject.toml`, 6.7 KB wheel) **and** zero-dependency TypeScript/JavaScript **`@loom-gateway/sdk`** (`sdk-ts/`, native Fetch + `ReadableStream` SSE for `/v1/chat/completions`, `/v1/responses`, `explainRoute`, and MCP).
  - Live React 19 + Astryx Operations Console with Dry-Run routing cost explainability, live Online Research Controllers cockpit, YAML policy validator & hot reload, and Virtual API Key / Policy Revision Governance.
  - Hardened Kubernetes Helm chart ([deploy/helm/loom/](deploy/helm/loom/) with dual PDBs, NetworkPolicies, and Prometheus Operator ServiceMonitor), cross-platform `release.yml` (Linux x86\_64/ARM64, macOS ARM64, GHCR, PyPI wheel), `cargo-deny` supply-chain enforcement, CycloneDX 1.5 SBOM, SRE Runbooks, and automated DR failover drill.

---

## Operations Console (Live Astryx + React 19 UI)

| Overview (Live Telemetry + Policy) | Routing Playground (Dry-Run + Live SSE) |
|---|---|
| ![Overview](docs/assets/screenshots/overview.png) | ![Playground](docs/assets/screenshots/playground.png) |

| Benchmarks & Evaluation | Monitoring & Governance (Provider Pool, Online Controllers & Key Governance) |
|---|---|
| ![Benchmarks](docs/assets/screenshots/benchmarks.png) | ![Monitoring](docs/assets/screenshots/monitoring.png) |

---

## Verified Benchmarks (4-vCPU Linux Cloud VM, Zero Paid APIs)

All measurements below were captured on a 4-vCPU x86\_64 Linux VM (15.6 GiB RAM, CPU-only, `redis:7-alpine`, compiled Go keep-alive loadgen `bench/loadgen`, release LTO binaries) and saved verbatim in `bench/results/`:

> **Methodology Note:** Cached mock-upstream throughput measures Loom's Rust data-plane ceiling and must never be compared directly against uncached real-LLM token generation throughput.

### Live Full-Stack Data-Plane & Streaming Suites (`bench/results/benchmark_v2_release.json`)

| Suite | Workload | Requests | Status | Throughput | Latency (p50 / p95 / p99) | Key Observation |
|---|---|---:|---|---:|---:|---|
| **Suite A** (Cached Peak) | L1+L2 cached JSON (`-c 64`) | 40,000 | 100% `200` | **21,393.64 RPS** | 2.29 / 7.59 / 9.94 ms | 100% L1 hits · **19.12 MB** proxy RSS (flat across soak) |
| **Suite B** (Uncached JSON) | Live Fast-First `loom_brain` + upstream (`-c 64`) | 3,000 | 100% `200` | **647.52 RPS** | 92.89 / 132.27 / 160.64 ms | `loom_brain` RSS **22.76 MB** (>300× vs legacy Laya CPU) |
| **Suite C** (SSE Streaming) | 24-chunk SSE streams (`-c 32`) | 1,000 | 100% `200` | **177.67 RPS** | TTFT p50 **93.53 ms** · ITL p50 **5.46 ms** | **0** truncated streams across 24,000 SSE chunks |
| **Suite D** (Zipf Multi-Turn) | Cold→Warm + Single-Flight (`-c 64`) | 2,000 | 100% `200` | **1,158.82 RPS** | 3.13 / 356.78 / 497.41 ms | 1,670 L1 HIT + 152 COALESCED (**91.1%** upstream avoided) |
| **Suite E** (Chaos v2) | 50% primary faults + `RetryBudget` (`-c 32`) | 2,000 | 1,307 `200` / 693 `502` | **593.16 RPS** | 50.92 / 71.63 / 84.96 ms | Failover active while `RetryBudget` bounds retry storms |

### Un-Leaked 150-Prompt OOD Routing & Safety Gate (`bench/results/ood_pareto/`)

| Strategy | OOD Accuracy (95% CI) | Severe Under-Route | Downstream Quality | AUQCC | Safety Recall / Benign FPR | CPU p95 Latency |
|---|---:|---:|---:|---:|---:|---:|
| `heuristic` | 79.3% `[72.7%, 86.0%]` | 34.0% | 0.807 | 0.81657 | 100.0% / 0.0% | 0.53 ms |
| `fast_stage1_int8` (Default) | **95.3% `[91.3%, 98.7%]`** | **0.0%** | **0.920** | **0.81907** | **100.0% / 0.0%** | **0.97 ms** |
| `embedded_rust_int8_student` (12.6 KB) | **96.7%** | — | — | — | Stage-0 edge guard | **0.85 ms** (Py) / **<0.05 ms** (Rust) |

---

## Local Quickstart (Zero API Keys)

```bash
# 1. Build stripped release binaries
cargo build --workspace --release

# 2. Start Redis 7
docker compose -f deploy/docker-compose.yml up -d redis

# 3. Start mock-upstream (:8081), Fast-First loom_brain (:8000), and loom-proxy (:8080)
./target/release/mock-upstream &
PYTHONPATH=python uv run --no-project --with fastapi --with uvicorn --with pydantic --with pydantic-settings --with httpx --with pyyaml --with numpy \
  uvicorn loom_brain.app:app --host 127.0.0.1 --port 8000 &
./target/release/loom-proxy &

# 4. Run the Operations Console (:5173)
(cd frontend && npm ci && npm run dev)
```

Or launch the full containerized stack (with the Operations Console on `:8088`, Prometheus on `:9090`, and Grafana on `:3000`):

```bash
docker compose -f deploy/docker-compose.yml --profile console up -d --build
```

### Lightweight Python (`sdk/`) & Zero-Dep TypeScript (`sdk-ts/`) SDKs

```python
from loom_sdk import LoomClient

with LoomClient("http://127.0.0.1:8080") as client:
    resp = client.chat("Explain Raft consensus in 3 bullets.", temperature=0.0)
    print(resp.loom.tier, resp.loom.cache, resp.loom.actual_cost_usd, resp.loom.cost_saved_usd)
```

```ts
import { LoomClient } from "@loom-gateway/sdk";

const loom = new LoomClient({ baseUrl: "http://127.0.0.1:8080", apiKey: process.env.LOOM_API_KEY });
const res = await loom.chat({ messages: [{ role: "user", content: "Capital of Japan?" }] }, { speculative: true });
console.log(res.content, res.receipt.tier, res.receipt.speculativeStatus, res.receipt.netSavedUsd);
```

---

## Verification & Research Commands

```bash
# Rust lint & 91 unit + integration tests (multi-cloud SSE, MCP, OTLP, SQLite WAL, hot-swap student, speculative cascade)
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace

# Python lint, 52 tests, OOD CI gate, break-even economics, provider contracts, and M8 research frontier
(cd python && uv sync --frozen && uv run ruff check . && uv run pytest -v -m "not slow_download")
PYTHONPATH=python uv run --no-project --with pydantic --with numpy --with pyyaml --with tabulate bash -lc '
  python -m loom_eval.ci_gate &&
  python -m loom_eval.provider_contracts &&
  python -m loom_eval.economics &&
  python -m loom_eval.research.run_all
'

# TypeScript SDK build & test + standalone Python wheel build
(cd sdk-ts && npm ci && npm run build && npm test)
uv build --out-dir /tmp/loom-sdk-dist sdk/

# Automated offline Disaster-Recovery failover drill & CycloneDX SBOM
python3 scripts/dr_drill.py
python3 scripts/generate_sbom.py -o sbom.cdx.json

# Operations Console build & Astryx doctor
(cd frontend && npm run build && npx astryx doctor)
```

---

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) · [docs/API_SPECIFICATION.md](docs/API_SPECIFICATION.md)
- [docs/KUBERNETES_AND_REDIS_HA.md](docs/KUBERNETES_AND_REDIS_HA.md) · [docs/RUNBOOKS.md](docs/RUNBOOKS.md)
- [docs/JS_TS_INTEGRATION.md](docs/JS_TS_INTEGRATION.md) · [sdk-ts/README.md](sdk-ts/README.md) · [SECURITY.md](SECURITY.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [CHANGELOG.md](CHANGELOG.md)
- [planning/LOOM_AUDIT.md](planning/LOOM_AUDIT.md) · [planning/TASK_REGISTRY.json](planning/TASK_REGISTRY.json) · [planning/SESSION_HANDOFF.md](planning/SESSION_HANDOFF.md)

## License

MIT License — see [LICENSE](LICENSE).
