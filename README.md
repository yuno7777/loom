<div align="center">

<h1>🧵 Loom</h1>
<p><strong>Cost &amp; Latency-Engineered OpenAI-Compatible Inference Router</strong></p>
<p><em>A blazing-fast Rust data plane with prefix-aware Redis memory + a 3-tier Python decision cascade that cuts LLM spend by up to 75.48% with zero dropped requests.</em></p>

<p>
  <a href="https://github.com/yuno7777/loom/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/yuno7777/loom/ci.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=CI" alt="CI Status"/></a>
  <img src="https://img.shields.io/badge/Rust-Axum%200.8%20%2B%20Tokio-DEA584?style=for-the-badge&logo=rust&logoColor=black" alt="Rust"/>
  <img src="https://img.shields.io/badge/Python-3.12%2B%20%7C%20FastAPI%20%2B%20uv-3776AB?style=for-the-badge&logo=python&logoColor=white" alt="Python"/>
  <img src="https://img.shields.io/badge/Cache-Redis%207%20%2B%20blake3-DC382D?style=for-the-badge&logo=redis&logoColor=white" alt="Redis"/>
  <img src="https://img.shields.io/badge/Observability-Prometheus%20%2B%20Grafana-F46800?style=for-the-badge&logo=grafana&logoColor=white" alt="Grafana"/>
  <img src="https://img.shields.io/badge/Zero--Key-Offline%20Ready-16A34A?style=for-the-badge" alt="Zero-Key Offline Ready"/>
</p>

<p>
  <a href="docs/LOOM_GUIDE.pdf"><img src="https://img.shields.io/badge/📘_Plain--English_Visual_Guide-PDF-1D4ED8?style=for-the-badge" alt="Visual PDF Guide"/></a>
  <a href="#-quickstart-zero-key-offline-mode"><img src="https://img.shields.io/badge/⚡_1--Command_Quickstart-Docker-0F172A?style=for-the-badge" alt="Quickstart"/></a>
  <a href="#-measured-benchmarks"><img src="https://img.shields.io/badge/📊_Real_Benchmarks-2M_Requests-15803D?style=for-the-badge" alt="Benchmarks"/></a>
  <a href="docs/ARCHITECTURE.md"><img src="https://img.shields.io/badge/🏗️_Architecture-Deep_Dive-7C3AED?style=for-the-badge" alt="Architecture"/></a>
</p>

</div>

---

## 💡 What is Loom? (In Plain English)

Sending every user prompt straight to a flagship AI model (\$5/\$15 per 1M tokens) is like hiring a Nobel laureate to answer *"What is the capital of Japan?"*—and then paying them again every time someone asks the same question, while your app crashes whenever the provider hits a `429` rate limit.

**Loom sits in front of your LLMs as a drop-in OpenAI-compatible traffic cop with a photographic memory:**

1. **Instant Memory (Rust + Redis + `blake3`):** Repeated prompts return straight from Redis in **0.788 ms** at **\$0** upstream cost. Multi-turn shared prefixes are tracked automatically.
2. **Smart 3-Tier Routing (Python):** Novel prompts go through a 3-tier cascade—**Tier 1 Local Laya** (421M ModernBERT-large) → **Tier 2 Gemini Decision 1** (`v1beta` for low-confidence, multimodal, or prompt-injection defense; degrades cleanly to offline heuristics with zero API keys) → **Tier 3 Safe Default** (`local_medium`).
3. **Zero-Drop Resilience:** Per-tier lock-free circuit breakers automatically fail over across backup tiers inside the same HTTP request on `429`/`502` errors, while stale session cancellation aborts superseded streams immediately.

---

## 📈 Headline Results (100% Measured Locally)

<table>
  <tr>
    <td align="center" width="25%">
      <h3>⚡ 21,087 RPS</h3>
      <sub><strong>2,000,000 requests</strong> • 100% OK<br/>Peak RSS: <strong>22.29 MB</strong> (8.82 MB idle)</sub>
    </td>
    <td align="center" width="25%">
      <h3>💰 75.48% Saved</h3>
      <sub><strong>$1,532.73</strong> vs $6,250 / 1M reqs<br/>Laya-only: <strong>0.00%</strong> under-routing</sub>
    </td>
    <td align="center" width="25%">
      <h3>🧠 71.16% Cache Hits</h3>
      <sub>Zipfian multi-turn corpus (<code>s=1.15</code>)<br/>p50 proxy overhead: <strong>0.845 ms</strong></sub>
    </td>
    <td align="center" width="25%">
      <h3>🛡️ 0 Dropped Reqs</h3>
      <sub><strong>50,000 / 50,000</strong> HTTP 200 OK<br/>Under 50% primary faults (35,073 failovers)</sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/assets/loom_benchmarks_1080p.png" alt="Loom 1080p Measured Performance & Unit Economics Dashboard" width="100%"/>
  <br/>
  <sub><em>1080p summary of real Phase 5 benchmark artifacts (<code>bench/results/*.json</code>) and live <code>X-Loom-*</code> response headers.</em></sub>
</p>

### 📡 Live Observability (Pre-Provisioned Grafana Dashboard)

<p align="center">
  <img src="docs/assets/grafana_dashboard_1080p.png" alt="Loom Live 1080p Grafana Observability Dashboard" width="100%"/>
  <br/>
  <sub><em>Real 1080p capture of <code>http://127.0.0.1:3000</code> (Grafana 11 + Prometheus) scraping <code>loom-proxy:8080/metrics</code> under live cache-hit &amp; <code>429</code>/<code>502</code> failover traffic.</em></sub>
</p>

---

## 🏗️ How It Works

```mermaid
flowchart LR
    Client["Client / loom_sdk"] -->|"POST /v1/chat/completions"| Proxy["loom-proxy (Rust / Axum :8080)"]
    Proxy <-->|"blake3 full + prefix keys"| Redis["Redis 7 (:6379)"]
    Proxy -->|"POST /v1/decide"| Brain["loom_brain (FastAPI :8000)"]
    Brain -->|"Tier 1 Fast Path"| Laya["convaiinnovations/laya (421M ModernBERT-large)"]
    Brain -->|"Tier 2 Low-Conf / Multimodal / Injection"| Gemini["gemini-decision-1 (v1beta) / Offline Heuristic"]
    Brain -->|"Tier 3 Timeout / Outage"| Safe["Safe Default (local_medium)"]
    Proxy -->|"Circuit Breaker + Auto-Failover"| Upstream["Upstream Tiers / mock-upstream (:8081)"]
    Proxy -->|"/metrics"| Prom["Prometheus (:9090)"] --> Graf["Grafana (:3000)"]
```

### Core Capabilities

<table>
  <tr>
    <td width="50%" valign="top">
      <strong>🦀 High-Throughput Rust Data Plane</strong><br/>
      <code>loom-proxy</code> (Axum 0.8 + Tokio) handles OpenAI JSON &amp; SSE streaming, <code>blake3</code> Redis caching, and stale session cancellation (<code>X-Loom-Session-Id</code>) at ~22 MB peak RAM.
    </td>
    <td width="50%" valign="top">
      <strong>🧠 3-Tier Python Decision Cascade</strong><br/>
      <code>loom_brain</code> pairs local <code>convaiinnovations/laya</code> with <code>gemini-decision-1</code> (<code>v1beta</code>, zero output tokens) for multimodal &amp; prompt-injection screening, plus deterministic offline fallback.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <strong>⚡ $0 Deterministic Chaos Simulator</strong><br/>
      <code>mock-upstream</code> replays realistic TTFT/ITL token streams and YAML-configured <code>429</code>/<code>502</code> fault storms so you can stress-test millions of requests for <strong>$0.00</strong>.
    </td>
    <td width="50%" valign="top">
      <strong>📊 Built-in Observability &amp; Receipt Headers</strong><br/>
      Every response includes 5 <code>X-Loom-*</code> headers (cache, tier, decision source, overhead ms, USD saved) plus a pre-provisioned Prometheus + Grafana dashboard.
    </td>
  </tr>
</table>

---

## ⚡ Quickstart (Zero-Key Offline Mode)

Runs the full 6-service stack (`loom-proxy`, `loom-brain`, `mock-upstream`, `redis`, `prometheus`, `grafana`) with **zero paid API keys**:

```bash
cp .env.example .env
docker compose -f deploy/docker-compose.yml up -d --build
```

Send a live OpenAI-compatible request and inspect the `X-Loom-*` receipt headers:

```bash
curl -i -sS -X POST http://127.0.0.1:8080/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{"model":"auto","messages":[{"role":"user","content":"What is the capital of Japan?"}]}'
```

```http
HTTP/1.1 200 OK
x-loom-cache: HIT
x-loom-tier: local_small
x-loom-decision-source: cache
x-loom-latency-ms: 0.788
x-loom-cost-saved-usd: 0.000278
```

### 🐍 2-Line Typed Python SDK (`loom_sdk`)

```python
from loom_sdk import LoomClient
resp = LoomClient("http://127.0.0.1:8080").chat("Explain Raft consensus in 3 bullets.")
print(resp.loom.tier, resp.loom.cache, resp.loom.cost_saved_usd)
```

---

## 📊 Measured Benchmarks

Every number below is extracted verbatim from local execution artifacts in [`bench/results/`](bench/results/).

### Data-Plane & Chaos Resilience Suites

| Suite | Workload | Requests | Success Rate | Throughput | Latency (p50 / p95 / p99) | Key Measurement |
| :--- | :--- | :---: | :---: | :---: | :---: | :--- |
| **Suite A** ([`oha_peak_2m.json`](bench/results/oha_peak_2m.json)) | Peak cached proxy throughput (`oha -c 256`) | 2,000,000 | **100.00%** | **21,086.69 RPS** | 6.53 / 35.08 / 49.01 ms | Peak RSS **22.29 MB** (8.82 MB idle) |
| **Suite B** ([`zipf_cache_bench.json`](bench/results/zipf_cache_bench.json)) | Zipfian multi-turn chat (`s=1.15`, `-c 64`) | 10,000 | **100.00%** | 174.85 RPS | 0.845 / 18.478 / 38.924 ms *(proxy)* | **71.16%** hit rate • **\$2.414360** saved |
| **Suite C** ([`oha_chaos_failover.json`](bench/results/oha_chaos_failover.json)) | 50% primary faults (35% `429` + 15% `502`, cache bypass) | 50,000 | **100.00%** | 272.32 RPS | 38.85 / 1,097.69 / 2,068.82 ms | **0 drops** • **35,073** failovers |

### Control-Plane Quality & Unit-Economics ([`loom_eval`](bench/results/eval_summary.json), 120 Labeled Prompts)

Evaluated at 500 input / 250 output tokens per request against the `frontier_reasoning` baseline (\$5.00/\$15.00 per 1M tokens = **\$6,250.00 / 1M reqs**):

| Strategy | Status | Routing Acc | Macro-F1 | Under-Route Rate | Injection Recall | Decision p50 / p95 (CPU) | Blended Cost / 1M Reqs | Cost Saved |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `heuristic_only` | EVALUATED | 90.00% | 0.9022 | 16.67% | 100.00% | 0.020 / 0.044 ms | \$1,532.73 | **75.48%** |
| `laya_local_only` | EVALUATED | 86.36% | 0.8555 | **0.00%** | 0.00% | 502.094 / 1,680.084 ms | \$2,468.41 | **60.51%** |
| `gemini_decision_1_only` | SKIPPED (no `GEMINI_API_KEY`) | — | — | — | — | — | — | — |
| **`cascade`** | EVALUATED | **90.00%** | **0.9022** | 16.67% | **100.00%** | 549.257 / 2,061.700 ms | **\$1,532.73** | **75.48%** |

<details>
<summary><strong>🖥️ Benchmark Hardware &amp; Toolchain Telemetry (<code>bench/results/hardware_profile.json</code>)</strong></summary>

- **OS:** Microsoft Windows NT 10.0.26300.0 (AMD64)
- **CPU:** 13th Gen Intel(R) Core(TM) i7-13620H (16 logical cores)
- **RAM:** 15.8 GB
- **GPU:** NVIDIA GeForce RTX 4060 Laptop GPU, 8188 MiB *(CPU PyTorch wheel used for `loom_eval`)*
- **Toolchains:** `rustc 1.98.1`, `cargo 1.98.1`, `uv 0.12.10`, `Python 3.12.14` (venv) / `3.13.15` (host), `oha 1.17.0`, `Docker 29.9.1`, `Docker Compose v5.6.0`

</details>

---

## 📚 Documentation & Visual Guides

<table>
  <tr>
    <td width="33%" align="center">
      <a href="docs/LOOM_GUIDE.pdf"><strong>📘 Plain-English Guide (PDF)</strong></a><br/>
      <sub>5-page visual overview, SVG flowchart &amp; 1-page interview cheat sheet</sub>
    </td>
    <td width="33%" align="center">
      <a href="docs/ARCHITECTURE.md"><strong>🏗️ Architecture</strong></a><br/>
      <sub>Data/control plane lifecycle, cascade, cache keying &amp; breakers</sub>
    </td>
    <td width="33%" align="center">
      <a href="docs/API_SPECIFICATION.md"><strong>🔌 API Specification</strong></a><br/>
      <sub>Endpoints, 5 <code>X-Loom-*</code> headers, error codes &amp; metrics</sub>
    </td>
  </tr>
  <tr>
    <td width="33%" align="center">
      <a href="docs/EXPERIMENTS_AND_BENCHMARKS.md"><strong>📊 Benchmarks Report</strong></a><br/>
      <sub>Full methodology, reproduction commands &amp; Suite A–D tables</sub>
    </td>
    <td width="33%" align="center">
      <a href="docs/DEPLOYMENT.md"><strong>🚀 Deployment Guide</strong></a><br/>
      <sub>Zero-key Docker, bare-metal release, live Gemini key &amp; GPU setup</sub>
    </td>
    <td width="33%" align="center">
      <a href="docs/SECURITY.md"><strong>🔒 Security &amp; Testing</strong></a><br/>
      <sub>Prompt-injection defense, cache isolation &amp; <a href="docs/TESTING_STRATEGY.md">Testing Strategy</a></sub>
    </td>
  </tr>
</table>

<details>
<summary><strong>🏛️ Architecture Decision Records (ADR-001 through ADR-005)</strong></summary>

- [ADR-001: Rust Data Plane & Python Control Plane](docs/decisions/ADR-001-rust-data-plane-python-control-plane.md)
- [ADR-002: Three-Tier Decision Cascade](docs/decisions/ADR-002-three-tier-decision-cascade.md)
- [ADR-003: Prefix-Aware Blake3 Redis Caching](docs/decisions/ADR-003-prefix-aware-blake3-redis-caching.md)
- [ADR-004: Circuit Breaker & Automatic Tier Failover](docs/decisions/ADR-004-circuit-breaker-and-tier-failover.md)
- [ADR-005: Deterministic Mock-Upstream Chaos Testing](docs/decisions/ADR-005-deterministic-mock-upstream-chaos-testing.md)

</details>
