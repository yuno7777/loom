# Experiments & Benchmarks

Every metric in this document is taken verbatim from local execution artifacts stored in `bench/results/`.

## 1. Hardware & Software Telemetry (`bench/results/hardware_profile.json`)

| Field | Measured Value |
| :--- | :--- |
| OS | Microsoft Windows NT 10.0.26300.0 (AMD64) |
| CPU | 13th Gen Intel(R) Core(TM) i7-13620H (16 logical cores) |
| Total RAM | 15.8 GB |
| GPU | NVIDIA GeForce RTX 4060 Laptop GPU, 8188 MiB *(CPU PyTorch wheel used for `loom_eval`)* |
| Rust / Cargo | `rustc 1.98.1` / `cargo 1.98.1` |
| Python / `uv` | `Python 3.13.15` (host) / `Python 3.12.14` (`uv` venv) / `uv 0.12.10` |
| Load Generator | `oha 1.17.0` |
| Docker / Compose | `Docker 29.9.1` / `Docker Compose v5.6.0` |

## 2. Reproduction Commands

```bash
# 1. Build release binaries and start Redis
cargo build --workspace --release
docker compose -f deploy/docker-compose.yml up -d redis

# 2. Generate deterministic Zipfian corpus (seed=42, s=1.15)
cd python && uv run python ../bench/generate_zipf_corpus.py

# 3. Execute Suites A, B, C, and D (configurable via LOOM_BENCH_REQUESTS, default 2000000)
uv run python ../bench/run_load_test.py
```

*Methodology note:* Suites A, B, and C isolate the Rust data plane (`loom-proxy`, Redis 7, `mock-upstream`) using a sub-millisecond in-process heuristic control-plane stub on port `8000` with `RUST_LOG=warn`. Suite D (`loom_eval`) directly benchmarks the real `convaiinnovations/laya` 421M ModernBERT-large model alongside `heuristic_only` and `cascade`.

---

## 3. Suite A: High-Volume Peak Throughput & Memory Footprint

Artifacts: `bench/results/oha_peak_2m.json`, `bench/results/memory_footprint.json`

- **Command:** `oha --no-tui --output-format json -n 2000000 -c 256 -m POST -H "Content-Type: application/json" -D bench/corpus/hot_prompt.json http://127.0.0.1:8080/v1/chat/completions`
- **Pilot (100,000 requests):** `23,619.89 RPS`

| Metric | Measured Value |
| :--- | :--- |
| Total Requests | 2,000,000 |
| HTTP `200 OK` Responses | 2,000,000 (100.00% success rate) |
| Total Duration | 94.847 s |
| Sustained Throughput | **21,086.69 RPS** |
| Latency Average | 12.133 ms |
| Latency p50 | 6.534 ms |
| Latency p95 | 35.084 ms |
| Latency p99 | 49.010 ms |
| Latency p99.9 | 72.497 ms |
| `loom-proxy` RSS Before | 8.82 MB |
| `loom-proxy` RSS Peak (during 2M reqs) | **22.29 MB** |
| `loom-proxy` RSS After | 13.02 MB |

---

## 4. Suite B: Zipfian Multi-Turn Cache-Reuse Benchmark

Artifact: `bench/results/zipf_cache_bench.json`

- **Corpus:** 10,000 multi-turn payloads (`seed=42`, Zipf exponent `s=1.15`, 250 conversation prefixes, concurrency `64`).

| Metric | Measured Value |
| :--- | :--- |
| Total Requests (`200 OK`) | 10,000 / 10,000 |
| Elapsed Time | 57.191 s |
| Client Throughput | 174.85 RPS |
| Full Cache Hits (`loom_cache_hits_total`) | 7,116 (**71.16%**) |
| Full Cache Misses (`loom_cache_misses_total`) | 2,884 |
| Proxy Overhead p50 | **0.845 ms** |
| Proxy Overhead p95 | 18.478 ms |
| Proxy Overhead p99 | 38.924 ms |
| Cumulative Cost Saved (`loom_cost_saved_usd_total`) | **\$2.414360** |

---

## 5. Suite C: Chaos Failover Under Load (Zero-Drop Verification)

Artifact: `bench/results/oha_chaos_failover.json`

- **Profile:** `mock-upstream` switched live to `chaos_failover` (`35%` HTTP `429` + `15%` HTTP `502` = **50% primary-tier failure rate** on `local_small`), `X-Loom-Cache-Bypass: true`, `-n 50000 -c 64`.

| Metric | Measured Value |
| :--- | :--- |
| Total Requests | 50,000 |
| HTTP `200 OK` Responses | **50,000 (100.00%, 0 dropped requests)** |
| Automatic Failover Events (`loom_failover_total`) | **35,073** |
| Sustained Throughput | 272.32 RPS |
| Latency p50 | 38.847 ms |
| Latency p95 | 1,097.695 ms |
| Latency p99 | 2,068.821 ms |

---

## 6. Suite D: `loom_eval` Quality-Parity & Unit-Economics

Artifacts: `bench/results/eval_summary.json`, `bench/results/eval_summary.csv`

- **Dataset:** 120 curated prompts (40 `local_small`, 40 `local_medium`, 30 `frontier_reasoning`, 10 adversarial prompt injections).
- **Pricing Baseline:** `frontier_reasoning` at \$5.00/1M input + \$15.00/1M output tokens (500 input / 250 output tokens per request = **\$6,250.00 / 1M requests**).
- **Device:** `cpu` (`GEMINI_API_KEY` unset -> `gemini_decision_1_only` honestly marked `SKIPPED (no GEMINI_API_KEY)`).

| Strategy | Status | Routing Acc | Macro-F1 | Under-Route Rate | Injection Recall | p50 ms | p95 ms | p99 ms | Blended Cost / 1M Reqs | Cost Reduction |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `heuristic_only` | EVALUATED | 90.00% | 0.9022 | 16.67% | 100.00% | 0.020 | 0.044 | 0.054 | \$1,532.73 | **75.48%** |
| `laya_local_only` | EVALUATED | 86.36% | 0.8555 | **0.00%** | 0.00% | 502.094 | 1,680.084 | 13,063.075 | \$2,468.41 | **60.51%** |
| `gemini_decision_1_only` | SKIPPED (no `GEMINI_API_KEY`) | — | — | — | — | — | — | — | — | — |
| `cascade` | EVALUATED | 90.00% | 0.9022 | 16.67% | 100.00% | 549.257 | 2,061.700 | 2,700.782 | \$1,532.73 | **75.48%** |

**Key Observations & Methodology Caveats (Baseline Artifacts):**
- Suite A measures **cached Redis replay** of a single hot prompt against `mock-upstream` — it isolates Rust proxy + Redis overhead and must not be compared directly to uncached real-LLM inference throughput.
- Suite B achieved 71.16% full-response cache hits (`prefix_cache_hits_total = 0` under baseline `prefix_window_messages = 4` vs. 2-message Zipf prefixes).
- Suite C's zero-drop measurement applies specifically to simulated non-streaming primary-tier `429`/`502` faults with healthy backup tiers.
- Suite D evaluates an internal 120-prompt dataset using flat 500/250 token assumptions; in baseline zero-key mode with `local_confidence_threshold = 0.85`, low-confidence CPU Laya outputs escalated to `heuristic_fallback`, explaining why baseline `cascade` matched `heuristic_only` accuracy while incurring Laya CPU latency.
