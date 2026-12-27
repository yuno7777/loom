# Loom

**Cost- and latency-engineered OpenAI-compatible inference router combining a Rust data plane, prefix-aware Redis caching, a 3-tier Python decision cascade, and deterministic chaos testing.**

[![Loom CI](https://github.com/yuno7777/loom/actions/workflows/ci.yml/badge.svg)](https://github.com/yuno7777/loom/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Axum%200.8%20%2B%20Tokio-DEA584?style=flat&logo=rust&logoColor=black)](https://www.rust-lang.org)
[![Python 3.12](https://img.shields.io/badge/Python-3.12-3776AB?style=flat&logo=python&logoColor=white)](https://python.org)
[![FastAPI](https://img.shields.io/badge/FastAPI-0.165-009688?style=flat&logo=fastapi&logoColor=white)](https://fastapi.tiangolo.com)
[![React 19](https://img.shields.io/badge/React-19%20%2B%20Astryx-111827?style=flat&logo=react&logoColor=white)](https://react.dev)
[![Redis 7](https://img.shields.io/badge/Redis-7%20%2B%20blake3-DC382D?style=flat&logo=redis&logoColor=white)](https://redis.io)
[![Docker](https://img.shields.io/badge/Docker-Compose-2496ED?style=flat&logo=docker&logoColor=white)](https://docker.com)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

<br />

![Loom Overview Console](docs/assets/screenshots/overview.png)

Loom sits in front of LLM inference endpoints as a drop-in OpenAI-compatible router. Instead of sending every prompt directly to an expensive frontier model, it serves repeated queries from Redis in under a millisecond, routes novel prompts across three cost tiers (`local_small`, `local_medium`, `frontier_reasoning`) using a 3-tier decision cascade, blocks prompt-injection attempts at the edge, and fails over automatically across backup tiers with zero dropped requests during upstream rate limits or gateway outages.

---

## Highlights

- **High-Throughput Rust Data Plane (`loom-proxy`):** Built on Axum 0.8 and Tokio for HTTP JSON and streaming SSE pass-through. Baseline Suite A sustained **21,086.69 cached RPS** across 2,000,000 mock-upstream replay requests with **22.29 MB** peak RSS.
- **Prefix-Aware `blake3` Redis Caching:** Canonicalizes chat messages and hashes both full payloads (`loom:cache:full:*`) for sub-millisecond JSON/SSE replay and shared conversation prefixes (`loom:cache:prefix:*`) for multi-turn reuse tracking (**71.16%** full hit rate on Zipfian traffic). Fails open safely if Redis is unreachable.
- **3-Tier Python Decision Cascade (`loom_brain`):** Tier 1 runs local `convaiinnovations/laya` (421M ModernBERT-large); Tier 2 escalates low-confidence, multimodal, or suspected prompt-injection traffic to `gemini-decision-1` (`v1beta`, zero output tokens) with deterministic offline heuristic fallback when `GEMINI_API_KEY` is unset; Tier 3 defaults safely to `local_medium` on control-plane timeouts.
- **Per-Tier Circuit Breakers & Automatic Failover:** Concurrent sharded `DashMap` state machines (`Closed` -> `Open` after 5 failures -> `Half-Open` after 15 s) walk `failover_chain` within the same HTTP request. Verified with **50,000 / 50,000** HTTP `200 OK` responses (**35,073** failovers, **0** drops) under simulated 50% primary-tier non-streaming fault injection.
- **Stale Request-ID Cancellation:** Tracks active `CancellationToken` handles per `X-Loom-Session-Id`. Superseding requests abort older in-flight control-plane calls and upstream SSE streams immediately (`499`) to avoid wasted token generation.
- **Deterministic $0 Chaos Simulator (`mock-upstream`):** Compiled Rust Axum upstream driven by `configs/chaos_profile.yaml` (`normal`, `load_bench`, `chaos_failover`) with hot-swappable profiles (`POST /admin/profile`), seeded PRNG `429`/`502` injection, and SSE streaming for multi-million request testing at zero API cost.
- **Transparent Receipt Headers & Typed SDK (`loom_sdk`):** Every `/v1/chat/completions` response includes `X-Loom-Cache`, `X-Loom-Tier`, `X-Loom-Decision-Source`, `X-Loom-Latency-Ms`, and `X-Loom-Cost-Saved-Usd`, parsed natively by the 2-line sync/async Python client.
- **Operations Console & Observability:** React 19 + Meta Astryx Neutral console (`frontend/`) alongside Prometheus scraping (`loom-proxy:8080/metrics`) and a pre-provisioned Grafana 11 dashboard.

---

## System Architecture

```mermaid
flowchart LR
    Client["Client / loom_sdk / Astryx Console"] -->|"POST /v1/chat/completions"| Proxy["loom-proxy (Rust / Axum :8080)"]
    Proxy <-->|"blake3 full + prefix keys"| Redis["Redis 7 (:6379)"]
    Proxy -->|"POST /v1/decide"| Brain["loom_brain (FastAPI :8000)"]
    Brain -->|"Tier 1 Fast Path"| Laya["convaiinnovations/laya (421M ModernBERT-large)"]
    Brain -->|"Tier 2 Low-Conf / Multimodal / Injection"| Gemini["gemini-decision-1 (v1beta) / Offline Heuristic"]
    Brain -->|"Tier 3 Timeout / Error"| Safe["Safe Default (local_medium)"]
    Proxy -->|"Circuit Breaker + Failover"| Upstream["Upstream Tiers / mock-upstream (:8081)"]
    Proxy -->|"/metrics"| Prom["Prometheus (:9090)"] --> Graf["Grafana (:3000)"]
```

- **Data plane (`rust/loom-proxy`)** terminates client HTTP/SSE traffic, enforces session-scoped stale request cancellation, queries Redis using `blake3` keys, manages per-tier circuit breakers, and emits Prometheus metrics.
- **Control plane (`python/loom_brain`)** executes the 3-tier decision cascade over `POST /v1/decide` without coupling PyTorch/Transformers into the Rust proxy hot path.
- **Chaos upstream (`rust/mock-upstream`)** simulates TTFT, ITL, SSE chunk streaming, and deterministic `429`/`502` error rates from `configs/chaos_profile.yaml`.
- **Console & observability (`frontend/`, `deploy/`)** expose live health checks, interactive prompt routing, Prometheus counters, and pre-provisioned Grafana panels.

---

## Interface & Workflows

### 1. Router Overview & Operational Health
Inspect live data-plane status, Redis connectivity, decision-cascade mode, measured Suite A latency percentiles, unit-economics breakdown, and per-tier circuit breaker states from the Astryx console.

![Router Overview](docs/assets/screenshots/overview.png)

### 2. Interactive Routing Playground
Send live prompts through `POST /v1/chat/completions` with preset complexity tiers, SSE streaming, Redis cache bypass, deterministic `429`/`502` fault injection, and session cancellation, inspecting all five `X-Loom-*` receipt headers and request trace history.

![Routing Playground](docs/assets/screenshots/playground.png)

### 3. Benchmarks & Decision Cascade Evaluation
Review verbatim Phase 5 load-test artifacts (Suites A, B, and C), 120-prompt `loom_eval` strategy comparisons (`heuristic_only`, `laya_local_only`, `gemini_decision_1_only`, `cascade`), blended cost per 1M requests, and recorded hardware telemetry.

![Benchmarks & Evaluation](docs/assets/screenshots/benchmarks.png)

### 4. Real-Time Monitoring, Chaos Control & Grafana
Scrape live Prometheus `/metrics` counters, monitor per-service health, and hot-switch `mock-upstream` chaos profiles (`normal`, `load_bench`, `chaos_failover`) without restarting containers, paired with the pre-provisioned Grafana 11 overview dashboard.

![Monitoring & Chaos](docs/assets/screenshots/monitoring.png)

![Grafana Observability Dashboard](docs/assets/grafana_dashboard_1080p.png)

---

## Tech Stack

| Layer | Technologies |
|---|---|
| **Data Plane** | Rust, Axum 0.8, Tokio, `reqwest`, `redis`, `blake3`, `dashmap`, `prometheus` |
| **Chaos Simulator** | Rust, Axum 0.8, Tokio, `serde_yaml`, seeded `StdRng` |
| **Control Plane** | Python 3.12+, FastAPI, Uvicorn, Pydantic v2, `uv`, `convaiinnovations/laya`, `google-genai` (`>=3.2.0`) |
| **SDK & Eval** | `httpx`, Pydantic v2, NumPy, `tabulate` |
| **Operations Console** | React 19, TypeScript, Vite, `@astryxdesign/core`, `@astryxdesign/theme-neutral`, Recharts |
| **Caching & Telemetry** | Redis 7 Alpine, Prometheus v2.55, Grafana 11.3 |
| **Load Testing & QA** | `oha`, `wiremock`, `pytest`, `respx`, `ruff`, `cargo clippy`, Docker Compose |

---

## Local Quickstart

Use Rust (`>= 1.85`), Python 3.12+, [uv](https://docs.astral.sh/uv/), Node.js 24, and Docker. The entire stack runs offline with zero API keys (`GEMINI_API_KEY` blank).

### Bare-metal services & console

```bash
cp .env.example .env
cargo build --workspace --release
docker compose -f deploy/docker-compose.yml up -d redis

# Terminal 1: deterministic mock upstream (:8081)
./target/release/mock-upstream

# Terminal 2: 3-tier decision cascade (:8000)
cd python && uv sync && uv run uvicorn loom_brain.app:app --host 127.0.0.1 --port 8000

# Terminal 3: Rust inference proxy (:8080)
./target/release/loom-proxy

# Terminal 4: Astryx operations console (:5173)
cd frontend && npm install && npm run dev
```

Open [the Loom Console](http://127.0.0.1:5173) or send a request directly to `http://127.0.0.1:8080/v1/chat/completions`:

```bash
curl -i -sS -X POST http://127.0.0.1:8080/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{"model":"auto","messages":[{"role":"user","content":"What is the capital of Japan?"}]}'
```

### 2-line Python SDK (`loom_sdk`)

```python
from loom_sdk import LoomClient
resp = LoomClient("http://127.0.0.1:8080").chat("Explain Raft consensus in 3 bullets.")
print(resp.loom.tier, resp.loom.cache, resp.loom.latency_ms, resp.loom.cost_saved_usd)
```

---

## Docker Compose

Boot all six backend and observability services (`redis`, `mock-upstream`, `loom-brain`, `loom-proxy`, `prometheus`, `grafana`) in zero-key offline mode:

```bash
cp .env.example .env
docker compose -f deploy/docker-compose.yml up -d --build
```

Exposed endpoints:
- `loom-proxy`: `http://127.0.0.1:8080` (`/v1/chat/completions`, `/healthz`, `/metrics`)
- `loom-brain`: `http://127.0.0.1:8000` (`/v1/decide`, `/healthz`, `/readyz`)
- `mock-upstream`: `http://127.0.0.1:8081` (`/v1/chat/completions`, `/admin/profile`)
- `prometheus`: `http://127.0.0.1:9090`
- `grafana`: `http://127.0.0.1:3000` (anonymous viewer enabled; admin `admin` / `loom-admin`)

To enable live Tier 2 `gemini-decision-1` evaluation via `google-genai` (`v1beta`), set `GEMINI_API_KEY` in `.env` before starting the stack.

---

## Configuration and Operations

| Setting | Purpose and default |
|---|---|
| `GEMINI_API_KEY` | Optional Google AI Studio key for live Tier 2 `gemini-decision-1`. Leave empty for Zero-Key Offline Mode (`heuristic_fallback`). |
| `LOOM_BRAIN_URL` | Control-plane base URL (`http://127.0.0.1:8000` locally, `http://loom-brain:8000` in Compose). |
| `LOOM_REDIS_URL` | Redis connection URL (`redis://127.0.0.1:6379`). Proxy fails open and increments `loom_cache_errors_total` if unreachable. |
| `LOOM_UPSTREAM_URL` | Upstream base URL expanded into `configs/routing_policy.yaml` (`http://127.0.0.1:8081`). |
| `LOOM_LOCAL_CONFIDENCE_THRESHOLD` | Minimum Tier 1 Laya confidence before escalating to Tier 2 (default `0.85`). |
| `LOOM_ROUTING_POLICY_PATH` | Path to tier pricing, failover chains, timeouts, and circuit-breaker policy (`configs/routing_policy.yaml`). |
| `LOOM_CHAOS_PROFILE_PATH` | Path to `mock-upstream` latency and fault profiles (`configs/chaos_profile.yaml`). |
| `LOOM_DEVICE` | Inference device for `convaiinnovations/laya`: `auto`, `cuda`, `mps`, or `cpu`. |
| `LOOM_ALLOW_TEST_HOOKS` | Enables `X-Loom-Test-Force-Low-Confidence` header for deterministic Tier 2 testing (`false` recommended in production). |
| `RUST_LOG` | Rust tracing filter (`info,loom_proxy=info,mock_upstream=info`; use `warn` during load testing). |

Operational behavior under failure:
- **Redis unreachable:** Requests bypass the cache transparently and increment `loom_cache_errors_total`.
- **`loom_brain` timeout or 5xx:** `loom-proxy` degrades immediately to Tier 3 (`safe_default_tier: local_medium`, `X-Loom-Decision-Source: safe_default`).
- **Upstream `429` / `502` / `503` / `504`:** Per-tier circuit breakers open after 5 consecutive failures and walk `failover_chain` within the same client request.
- **Prompt injection detected:** Returns `400 Bad Request` (`type: "policy_violation"`, `X-Loom-Tier: blocked`) without caching or calling upstream inference.

---

## Measured Benchmarks

All results below are taken verbatim from saved execution artifacts in `bench/results/` captured on an Intel Core i7-13620H (16 logical cores, 15.8 GB RAM, Windows NT 10.0.26300.0, `rustc 1.98.1`, `uv 0.12.10`, `oha 1.17.0`, CPU PyTorch wheel for `loom_eval`).

### Data-Plane & Chaos Resilience Suites

| Suite | Workload | Requests | Success Rate | Throughput | Latency (p50 / p95 / p99) | Artifact Finding |
|---|---|---:|---:|---:|---:|---|
| **Suite A** (`oha_peak_2m.json`) | Peak cached proxy (`oha -c 256`) | 2,000,000 | 100.00% | 21,086.69 RPS | 6.53 / 35.08 / 49.01 ms | Peak RSS 22.29 MB (8.82 MB idle, 13.02 MB post-run) |
| **Suite B** (`zipf_cache_bench.json`) | Zipfian multi-turn (`s=1.15`, `-c 64`) | 10,000 | 100.00% | 174.85 RPS | 0.845 / 18.478 / 38.924 ms | 71.16% full cache hit rate (7,116 hits) · \$2.414360 saved |
| **Suite C** (`oha_chaos_failover.json`) | 35% `429` + 15% `502` (cache bypass) | 50,000 | 100.00% | 272.32 RPS | 38.85 / 1,097.69 / 2,068.82 ms | 0 dropped requests · 35,073 automatic failovers |

### Control-Plane Evaluation (`loom_eval`, 120 Labeled Prompts)

Evaluated at 500 input / 250 output tokens per request against the `frontier_reasoning` baseline (\$5.00/\$15.00 per 1M tokens = \$6,250.00 per 1M requests):

| Strategy | Status | Routing Acc | Macro-F1 | Under-Route | Inj. Recall | Decision p50 / p95 (CPU) | Blended Cost / 1M Reqs | Cost Reduction |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `heuristic_only` | Evaluated | 90.00% | 0.9022 | 16.67% | 100.00% | 0.020 / 0.044 ms | \$1,532.73 | 75.48% |
| `laya_local_only` | Evaluated | 86.36% | 0.8555 | 0.00% | 0.00% | 502.094 / 1,680.084 ms | \$2,468.41 | 60.51% |
| `gemini_decision_1_only` | Skipped (no key) | — | — | — | — | — | — | — |
| `cascade` | Evaluated | 90.00% | 0.9022 | 16.67% | 100.00% | 549.257 / 2,061.700 ms | \$1,532.73 | 75.48% |

Reproduce all four benchmark suites locally:

```bash
cd python
uv run python ../bench/generate_zipf_corpus.py
uv run python ../bench/run_load_test.py
```

---

## Testing and Code Quality

```bash
# Rust data plane formatting, lints, and unit/integration tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Python control plane, SDK, and cascade contract tests
cd python && uv lock --check && uv run ruff check . && uv run pytest -v

# Frontend TypeScript build and Astryx verification
cd frontend && npm run build && npx astryx doctor
```

GitHub Actions (`.github/workflows/ci.yml`) runs `rust-ci`, `python-ci`, `frontend-ci`, and `docker-build` in parallel on every push and pull request.

---

## Repository Documentation

- [docs/LOOM_GUIDE.pdf](docs/LOOM_GUIDE.pdf): Plain-English 5-page visual guide with system flowchart, benchmark summary, and interview cheat sheet.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): Request lifecycle, data/control plane separation, `blake3` prefix cache, circuit breakers, and cancellation mechanics.
- [docs/API_SPECIFICATION.md](docs/API_SPECIFICATION.md): Endpoints, request/response schemas, `X-Loom-*` header definitions, error codes, and Prometheus metric catalog.
- [docs/EXPERIMENTS_AND_BENCHMARKS.md](docs/EXPERIMENTS_AND_BENCHMARKS.md): Benchmark methodology, hardware telemetry, reproduction steps, and Suite A–D tables.
- [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md): Zero-key Docker Compose setup, bare-metal release runbook, GPU vs. CPU configuration, and live `GEMINI_API_KEY` activation.
- [docs/SECURITY.md](docs/SECURITY.md): Prompt-injection defense, cache-poisoning controls, secret hygiene, and graceful degradation guarantees.
- [docs/TESTING_STRATEGY.md](docs/TESTING_STRATEGY.md): Unit, integration, contract, chaos, and multi-million request testing pyramid.
- [docs/decisions/](docs/decisions/): Architecture Decision Records (`ADR-001` through `ADR-005`).

---

## License

This project is licensed under the MIT License.
