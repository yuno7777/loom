# Loom

**A fast, open-source AI gateway that automatically routes every prompt to the right model—cutting LLM spend without sacrificing answer quality.**

[![Loom CI](https://github.com/yuno7777/loom/actions/workflows/ci.yml/badge.svg)](https://github.com/yuno7777/loom/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Axum%20%2B%20Tokio-DEA584?style=flat&logo=rust&logoColor=black)](https://www.rust-lang.org)
[![Python 3.12](https://img.shields.io/badge/Python-3.12-3776AB?style=flat&logo=python&logoColor=white)](https://python.org)
[![TypeScript SDK](https://img.shields.io/badge/TypeScript-Zero--Dep%20SDK-3178C6?style=flat&logo=typescript&logoColor=white)](sdk-ts/)
[![React 19](https://img.shields.io/badge/Console-React%2019%20%2B%20Astryx-111827?style=flat&logo=react&logoColor=white)](frontend/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Loom sits between your app and your LLM providers as a drop-in OpenAI-compatible gateway (`/v1/chat/completions`, `/v1/responses`, `/v1/embeddings`, `/v1/models`). Simple questions go to fast, low-cost models; complex reasoning goes to frontier models—automatically.

It runs **100% offline with zero API keys or GPUs** out of the box so you can try the entire stack locally in under a minute.

---

## Why Loom?

- **Smart Cost-Saving Routing:** Routes each request in ~1 ms on CPU (`95.3%` accuracy, `0%` severe under-routing), with optional speculative small-model drafting and live self-tuning controllers.
- **One API for Every Provider:** Connect OpenAI, Anthropic, Google Gemini, Vertex AI, AWS Bedrock, Azure OpenAI, Groq, vLLM, SGLang, or Ollama behind one endpoint with full streaming support and automatic failover.
- **Fast Two-Layer Caching:** Combines in-memory and Redis response caching, request coalescing for duplicate traffic spikes, and provider-native prompt caching to cut both latency and token bills.
- **Built-In Safety & Multi-Tenant Controls:** Blocks prompt injections (including multilingual and obfuscated attacks), redacts secrets/PII, secures external MCP tools, and enforces per-tenant API keys, budgets, and rate limits.
- **Live Operations Console & Lightweight SDKs:** Inspect live traffic, test prompts, validate policy YAML, and manage virtual API keys in the web console, or integrate with our lightweight Python (`loom-sdk`) and zero-dependency TypeScript (`@loom-gateway/sdk`) clients.

---

## Operations Console (v0.4)

| Overview | Routing Playground |
|---|---|
| ![Overview](docs/assets/screenshots/overview.png) | ![Playground](docs/assets/screenshots/playground.png) |

| Benchmarks & Evaluation | Monitoring & Governance |
|---|---|
| ![Benchmarks](docs/assets/screenshots/benchmarks.png) | ![Monitoring](docs/assets/screenshots/monitoring.png) |

---

## Measured Performance

Benchmarked on a 4-vCPU CPU-only Linux VM with Redis 7 and zero paid APIs ([full methodology & artifacts](bench/results/)):

| Metric | Result | Context |
|---|---:|---|
| **Cached Proxy Ceiling** | **21,394 RPS** | 2.3 ms p50 latency · ~19 MB proxy RAM (mock upstream) |
| **Routing Decision Speed** | **< 1.3 ms p95** | CPU-only default router (`< 0.05 ms` in embedded Rust mode) |
| **Routing Accuracy (OOD)** | **95.3%** | `0.0%` severe under-routing across 150 held-out prompts |
| **Prompt-Injection Defense** | **100% recall** | `0.0%` false positives on benign & defensive prompts |
| **Streaming Reliability** | **0 dropped streams** | Verified across 24,000 live SSE chunks and chaos failover |

> Cached mock-upstream throughput measures gateway overhead and should not be compared directly to real-model token generation speed.

---

## Quickstart (Zero API Keys)

Launch the full gateway, router, Redis cache, mock LLM backend, and live Operations Console (`http://localhost:8088`) with Docker:

```bash
docker compose -f deploy/docker-compose.yml --profile console up -d --build
```

Then send a request with any OpenAI client—or use Loom's lightweight SDKs to read per-request routing and savings headers:

```python
# Python — pip/uv install from sdk/
from loom_sdk import LoomClient

with LoomClient("http://127.0.0.1:8080") as client:
    resp = client.chat("Explain Raft consensus in 3 bullets.")
    print(resp.loom.tier, resp.loom.cache, f"${resp.loom.cost_saved_usd:.5f} saved")
```

```ts
// TypeScript / JavaScript — sdk-ts/ (@loom-gateway/sdk)
import { LoomClient } from "@loom-gateway/sdk";

const loom = new LoomClient({ baseUrl: "http://127.0.0.1:8080" });
const res = await loom.chat({
  messages: [{ role: "user", content: "What is the capital of Japan?" }],
});
console.log(res.content, res.receipt.tier, res.receipt.netSavedUsd);
```

---

## Architecture at a Glance

| Component | Stack | Role |
|---|---|---|
| [`rust/loom-proxy`](rust/loom-proxy) | Rust · Axum · Tokio | High-throughput API gateway, caching, streaming translation, failover, auth, and MCP guardrails |
| [`python/loom_brain`](python/loom_brain) | Python · FastAPI | Routing intelligence, safety screening, and optional online adaptive controllers |
| [`frontend`](frontend) | React 19 · TypeScript · Astryx | Live operations console for testing routes, inspecting telemetry, and managing keys & policies |
| [`sdk`](sdk) / [`sdk-ts`](sdk-ts) | Python / TypeScript | Minimal-dependency client SDKs with built-in routing & cost receipt parsing |
| [`deploy/helm/loom`](deploy/helm/loom) | Kubernetes · Helm | Production deployment chart with autoscaling, PDBs, NetworkPolicies, and Prometheus alerts |

---

## Running Tests Locally

```bash
# Rust gateway tests & lint
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace

# Python router, safety & evaluation tests
(cd python && uv sync --frozen && uv run ruff check . && uv run pytest -v -m "not slow_download")

# TypeScript SDK & Operations Console checks
(cd sdk-ts && npm ci && npm run build && npm test)
(cd frontend && npm ci && npm run build && npx astryx doctor)
```

---

## Documentation

- **Architecture & APIs:** [Architecture Guide](docs/ARCHITECTURE.md) · [API Specification](docs/API_SPECIFICATION.md) · [Changelog](CHANGELOG.md)
- **Production & Ops:** [Kubernetes & Redis HA](docs/KUBERNETES_AND_REDIS_HA.md) · [SRE Runbooks](docs/RUNBOOKS.md) · [Security Policy](SECURITY.md)
- **SDKs & Contributing:** [TypeScript SDK](sdk-ts/README.md) · [JS/TS OpenAI Integration](docs/JS_TS_INTEGRATION.md) · [Contributing](CONTRIBUTING.md)

## License

MIT License — see [LICENSE](LICENSE).
