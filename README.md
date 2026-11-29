# Loom: Cost & Latency-Engineered Inference Router

Loom is a production-grade, OpenAI-compatible LLM inference router that separates a high-throughput **Rust data plane** (`loom-proxy` + `mock-upstream`) from a **3-tier Python decision cascade** (`loom_brain` + `loom_sdk` + `loom_eval`). It combines prefix-aware `blake3` Redis caching, per-tier circuit breakers with automatic zero-drop failover, stale request-ID cancellation, and Prometheus/Grafana observability.

## Architecture

```mermaid
flowchart LR
    Client["Client / loom_sdk"] -->|"POST /v1/chat/completions"| Proxy["loom-proxy (Rust / Axum :8080)"]
    Proxy <-->|"blake3 full + prefix keys"| Redis["Redis 7 (:6379)"]
    Proxy -->|"POST /v1/decide"| Brain["loom_brain (FastAPI :8000)"]
    Brain -->|"Tier 1 Fast Path"| Laya["convaiinnovations/laya (421M ModernBERT-large)"]
    Brain -->|"Tier 2 Low-Conf / Multimodal / Injection"| Gemini["gemini-decision-1 (v1beta) / Offline Heuristic"]
    Brain -->|"Tier 3 Failure"| Safe["Safe Default (local_medium)"]
    Proxy -->|"Circuit Breaker + Failover"| Upstream["Upstream Tiers / mock-upstream (:8081)"]
    Proxy -->|"/metrics"| Prom["Prometheus (:9090)"] --> Graf["Grafana (:3000)"]
```

## Quickstart (Zero-Key Offline Mode)

Loom runs end-to-end with zero paid API keys (`GEMINI_API_KEY` unset):

```bash
cp .env.example .env
docker compose -f deploy/docker-compose.yml up -d --build
```

Verify a live routed request:

```bash
curl -i -sS -X POST http://127.0.0.1:8080/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{"model":"auto","messages":[{"role":"user","content":"What is the capital of Japan?"}]}'
```

## 2-Line Python SDK (`loom_sdk`)

```python
from loom_sdk import LoomClient
resp = LoomClient("http://127.0.0.1:8080").chat("Explain Raft consensus in 3 bullets.")
print(resp.loom.tier, resp.loom.cache, resp.loom.cost_saved_usd)
```

## Measured Benchmark Results

All metrics below were captured directly from local execution artifacts in `bench/results/` on the following hardware profile (`bench/results/hardware_profile.json`):

- **OS:** Microsoft Windows NT 10.0.26300.0 (AMD64)
- **CPU:** 13th Gen Intel(R) Core(TM) i7-13620H (16 logical cores)
- **RAM:** 15.8 GB
- **GPU:** NVIDIA GeForce RTX 4060 Laptop GPU (8188 MiB) *(Note: PyTorch wheel ran `convaiinnovations/laya` on CPU during `loom_eval`)*
- **Toolchains:** `rustc 1.98.1`, `uv 0.12.10`, `Python 3.12.14` (venv) / `3.13.15` (host), `oha 1.17.0`, `Docker 29.9.1`

### Data-Plane & Resilience Benchmarks

| Suite | Workload | Requests | Success Rate | Throughput (RPS) | Latency (p50 / p95 / p99) | Key Metric |
| :--- | :--- | :---: | :---: | :---: | :---: | :--- |
| **Suite A** (`oha_peak_2m.json`) | Peak cached proxy throughput (`-c 256`) | 2,000,000 | 100.00% | **21,086.7** | 6.53 ms / 35.08 ms / 49.01 ms | Peak RSS: **22.29 MB** (8.82 MB idle) |
| **Suite B** (`zipf_cache_bench.json`) | Zipfian multi-turn corpus (`s=1.15`, `-c 64`) | 10,000 | 100.00% | 174.85 | 0.845 ms / 18.478 ms / 38.924 ms (proxy overhead) | Full Cache Hit Rate: **71.16%**, Saved: **\$2.41436** |
| **Suite C** (`oha_chaos_failover.json`) | 50% primary faults (35% `429` + 15% `502`, cache bypass) | 50,000 | **100.00%** (50,000/50,000) | 272.32 | 38.85 ms / 1,097.69 ms / 2,068.82 ms | **0 dropped requests**, **35,073** failovers |

### Control-Plane Quality & Unit-Economics (`loom_eval`, 120 Labeled Prompts)

Evaluated at 500 input / 250 output tokens per request against the `frontier_reasoning` baseline (\$5.00/\$15.00 per 1M tokens = \$6,250.00 per 1M requests):

| Strategy | Status | Routing Acc | Macro-F1 | Under-Route Rate | Injection Recall | Decision p50 / p95 (CPU) | Blended Cost / 1M Reqs | Cost Reduction |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `heuristic_only` | EVALUATED | 90.00% | 0.9022 | 16.67% | 100.00% | 0.020 ms / 0.044 ms | \$1,532.73 | **75.48%** |
| `laya_local_only` | EVALUATED | 86.36% | 0.8555 | **0.00%** | 0.00% | 502.094 ms / 1,680.084 ms | \$2,468.41 | **60.51%** |
| `gemini_decision_1_only` | SKIPPED (no `GEMINI_API_KEY`) | — | — | — | — | — | — | — |
| `cascade` | EVALUATED | 90.00% | 0.9022 | 16.67% | 100.00% | 549.257 ms / 2,061.700 ms | \$1,532.73 | **75.48%** |

## Documentation

- [Plain-English Visual Guide (PDF)](docs/LOOM_GUIDE.pdf)
- [Architecture](docs/ARCHITECTURE.md)
- [API Specification](docs/API_SPECIFICATION.md)
- [Deployment Guide](docs/DEPLOYMENT.md)
- [Experiments & Benchmarks](docs/EXPERIMENTS_AND_BENCHMARKS.md)
- [Security](docs/SECURITY.md)
- [Testing Strategy](docs/TESTING_STRATEGY.md)
- Architecture Decision Records:
  - [ADR-001: Rust Data Plane & Python Control Plane](docs/decisions/ADR-001-rust-data-plane-python-control-plane.md)
  - [ADR-002: Three-Tier Decision Cascade](docs/decisions/ADR-002-three-tier-decision-cascade.md)
  - [ADR-003: Prefix-Aware Blake3 Redis Caching](docs/decisions/ADR-003-prefix-aware-blake3-redis-caching.md)
  - [ADR-004: Circuit Breaker & Automatic Tier Failover](docs/decisions/ADR-004-circuit-breaker-and-tier-failover.md)
  - [ADR-005: Deterministic Mock-Upstream Chaos Testing](docs/decisions/ADR-005-deterministic-mock-upstream-chaos-testing.md)
