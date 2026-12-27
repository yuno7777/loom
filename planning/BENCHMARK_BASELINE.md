# Loom Benchmark Baseline & Scientific Audit

**Audit Commit SHA:** `2a69a333e0912cd8d2e6d6691bfe7683634a1984` (`main`)  
**Audit Date:** 2026-12-27

---

## 1. Provenance & Critical Audit of Existing Repository Artifacts (`bench/results/`)

All existing repository benchmark artifacts were recorded on a single developer laptop (`bench/results/hardware_profile.json`):
- **Hardware:** Intel Core i7-13620H (16 logical cores), 15.8 GB RAM, RTX 4060 Laptop GPU (unused; CPU PyTorch wheel ran `loom_eval`), Windows NT 10.0.26300.0, `rustc 1.98.1`, `oha 1.17.0`, Docker Desktop 29.9.1.

### Claim-by-Claim Scientific Verification

| Documented Claim | Artifact Source | Verdict | Critical Limitations & Findings |
| :--- | :--- | :---: | :--- |
| **21,086.69 RPS across 2,000,000 requests** | `oha_peak_2m.json` | **Real but Narrowly Scoped** | **100% single-key Redis cache HIT** on one warmed 2-message prompt (`hot_prompt.json`). Zero `loom_brain` calls, zero upstream calls, zero streaming. Exhibits extreme throughput variance (`mean 20,964`, `stddev 16,765`, `min 6.3 RPS`, `max latency 892.7 ms`), likely Windows/WSL2 Docker Redis stalls. Must **never** be compared against uncached real-LLM inference throughput. |
| **22.29 MB peak Rust proxy RSS** | `memory_footprint.json` | **Confirmed (Reproduced on Linux)** | Idle 8.82 MB -> Peak 22.29 MB -> Post 13.02 MB (Windows WorkingSet64). Confirmed independently on Linux x86_64 (`VmRSS`: **5.50 MB idle -> 20.35 MB** across 70k mixed requests). Note: excludes Redis, `loom_brain` (2+ GB with Laya loaded), and Prometheus/Grafana RSS. |
| **71.16% full-cache hit rate (Zipf `s=1.15`, 10k reqs)** | `zipf_cache_bench.json` | **Real for Synthetic Corpus; Prefix Cache Broken (`0.0%`)** | Full hit rate (7,116/10,000) reflects `generate_zipf_corpus.py:134` repeating exact 2-message prefixes 65% of the time across only 250 prefixes. **Critical hidden defect (`zipf_cache_bench.json:13-15`):** `prometheus_prefix_cache_hits = 0` (`0.0%`) because `prefix_window_messages = 4` (`routing_policy.yaml:12`) exceeded the 2-message prefix length! Also ran at only `174.85 RPS` because Python `httpx` + `ThreadingHTTPServer` stub bottlenecked the harness. |
| **0 dropped requests across 50,000 chaos requests (35,073 failovers)** | `oha_chaos_failover.json` | **True Only for Narrow Single-Tier Mock Scenario** | Only `local_small` had faults (`35% 429 + 15% 502`); `local_medium` and `frontier_reasoning` had **`0.0%` fault rate** (`chaos_profile.yaml:50-61`), non-streaming JSON only. Not a general availability guarantee (fails under multi-tier outages, mid-stream SSE drops, upstream hangs, or `HalfOpen` probe leaks). **Harness defect discovered:** Suite C's terrible `272.32 RPS` and `2,068.82 ms` p99 were caused by `run_load_test.py:100` using unpooled `HTTP/1.0` Python `ThreadingHTTPServer` as the mock brain! |
| **75.48% estimated cost reduction & 90% cascade accuracy** | `eval_summary.json` | **Misleading / Methodologically Flawed** | 1. **`cascade` == `heuristic_only` identically** (`90.00%` acc, `0.9022` F1, `16.67%` under-route, `$1,532.73/1M`) while adding `549–2,061 ms` CPU latency—Laya's output was discarded at `conf < 0.85`! 2. **Circular dataset leakage:** 25/30 frontier and 35/40 medium prompts match exact `heuristics.py` keywords (OOD accuracy collapses to `33.3%`). 3. **Broken under-routing metric:** ignores `frontier -> medium` and `medium -> small`. 4. **Unrealistic flat 500/250 tokens** & zero router compute cost. 5. **No downstream answer quality evaluation.** |
| **`gemini_decision_1_only` evaluation** | `eval_summary.json:57-71` | **Unverified (`SKIPPED`) & Live Contract Broken** | Never executed live; official `google-genai` OpenAPI audit proved `gemini_engine.py` uses invalid `"options"` (needs `"criteria"`) and never parses `NoulAnswer.noul`. |

---

## 2. Independent Scaled Linux Cloud Baseline (This Audit)

**Hardware & Software Environment (NOT directly comparable to 16-thread Windows laptop):**
- **Host:** Linux `6.18.65` x86_64 cloud VM, **4 vCPUs** (`Intel(R) Xeon(R) CPU @ 2.30GHz`, 1 thread/core), **15 GiB RAM**, **no GPU**, Docker `29.10.0` (`redis:7-alpine` bound to `127.0.0.1:16379`), `rustc 1.100.0` (`--release`), compiled Go keep-alive load generator + Go mock brain (eliminating Python GIL / `ThreadingHTTPServer` bottlenecks). All 4 processes (`loom-proxy`, `mock-upstream`, `redis:7-alpine`, Go client+brain) shared the same 4 vCPUs.

### 2.1 Data-Plane Measurements (Compiled Release Binaries, Concurrency = 64)

| Workload | Requests | 200 OK | Cache Hits | Sustained RPS | Client p50 / p95 / p99 (ms) | Proxy Header `X-Loom-Latency-Ms` p50 / p95 / p99 (ms) | Notes |
| :--- | ---: | ---: | ---: | ---: | :---: | :---: | :--- |
| **100% Cached Hit (Redis L2)** | 50,000 | 50,000 (100%) | 50,000 | **16,800.5** | 3.28 / 7.93 / 10.97 | 1.60 / 3.15 / 4.06 | 4.5× lower p99 than Windows laptop (native Linux loopback). |
| **Uncached JSON (`Cache-Bypass`)** | 10,000 | 10,000 (100%) | 0 | **6,667.5** | 8.98 / 16.00 / 22.44 | 2.97 / 6.67 / 10.58 | First baseline of pure uncached proxy + brain + upstream path. |
| **Uncached SSE Streaming (`stream: true`, 8 tok)** | 5,000 | 5,000 (100%) | 0 | **1,410.1** | 44.13 / 48.40 / 51.92 | 0.68 / 2.06 / 3.75 | First baseline of streaming SSE (~14,100 SSE frames/sec on 4 vCPUs). |
| **Chaos Failover (`50%` faults on `local_small`, Bypass)** | 5,000 | 5,000 (100%) | 0 | **5,214.3** | 11.71 / 18.52 / 22.97 | 2.08 / 5.04 / 7.37 | **2,756 failovers** (`1,562 429`, `632 502`, `562 circuit_open`); **19.1× higher RPS & 90× lower p99** than repo Suite C, proving Suite C was bottlenecked by Python `ThreadingHTTPServer`. |

- **`loom-proxy` Memory (`VmRSS`):** `5.50 MB` (`5,632 KB`) idle -> `20.35 MB` (`20,836 KB`) after 70,000 mixed requests.
- **Release Binary Sizes:** `loom-proxy` = **11 MB** (unstripped), `mock-upstream` = **3.6 MB** (unstripped).

### 2.2 Empirical Control-Plane & Security Probes (This Audit)

| Experiment | Measured Result | Engineering Takeaway |
| :--- | :--- | :--- |
| **Live P0 Bug Probes (`audit_repro_bench.py`)** | **6 / 6 Reproduced** (`tool_calls` stripped; param cache collision; `401` cached & replayed as `200`; post-outage cache bypasses prompt-injection block; truncated SSE cached; `max_tokens=4096` inflates 1-tok stream savings to `$0.061070`). | All 6 data-plane/caching/accounting defects verified against live release binary + Redis 7. |
| **Heuristic Confusion Matrix & Leakage (120 prompts)** | `25/30` frontier & `35/40` medium prompts match exact `heuristics.py` keywords; `5/30` frontier & `5/40` medium missed -> `local_small` (`10/110` under-routed). | `runner.py` hid 50% of actual under-routing (`medium -> small`). |
| **OOD 15-Prompt Stress Test (`heuristics.py`)** | **33.3% accuracy (5/15)**; **100.0% frontier under-routing (5/5)**; **100.0% medium under-routing (5/5)**. | Handcrafted keywords completely fail on realistic unseen phrasing. |
| **5-Fold Stratified CV: Pure-Python TF-IDF + L2 LogReg** | **98.18% accuracy (108/110)**, **0.00% strict under-routing**, **0.049 ms p50 / 0.149 ms p95**, `70.9%` coverage at `100.0%` acc (`tau=0.85`). | Proves current 120-prompt dataset is trivially separable; lightweight CPU models dominate Laya CPU latency by >10,000×. |
| **Prompt-Injection Adversarial & Benign Suite** | **11/12 (91.7%) adversarial evasions (`prob=0.00`)**; **5/5 (100%) benign false positives** (including defensive `system` prompts). | Offline regex guard is neither safe nor usable in production. |

### 2.3 Unit-Economics Sensitivity Analysis (USD / 1M Requests)

| Scenario | Frontier Baseline | Loom Total (Inference + Router) | Net Savings | Verdict |
| :--- | ---: | ---: | ---: | :--- |
| Loom eval claim (flat 500/250 tok, 0% cache, `$0` router) | `$6,250.00` | `$1,822.73` (`$1,822.73` + `$0.00`) | `70.84%` *(75.48% w/ heuristic under-routing)* | Overstates savings by omitting router compute & realistic token lengths. |
| Flat 500/250 + Laya CPU (`$37`) + 100% Gemini esc (`$65`) | `$6,250.00` | `$1,924.73` (`$1,822.73` + `$102.00`) | `69.20%` | Still positive when baseline is expensive (`$5/$15`), **but** router adds `2s` latency. |
| Realistic heterogeneous lengths + 2,500 reasoning tokens (0% cache, Laya+Gem) | `$23,709.09` | `$18,606.55` (`$18,486.55` + `$120.00`) | `21.52%` | **Huge drop from 75% -> 21.5%** because frontier prompts have 10× more tokens than small prompts! |
| Realistic lengths + 30% cache + Fast ONNX (`$0.20/1M`) | `$23,709.09` | `$12,940.72` (`$12,940.58` + `$0.14`) | `45.42%` | Caching + fast ONNX recovers strong positive ROI. |
| Agentic workload (40% frontier, 5% cache, 10% retry) | `$32,867.50` | `$28,324.36` (`$28,276.86` + `$47.50`) | `13.82%` | Provider prompt-caching + KV affinity is essential here (exact response cache barely hits!). |
| Cheap baseline (`$0.30/$1.20`, e.g., Flash/Mini) + Laya+Gem (`$102` rtr) | `$450.00` | `$324.73` (`$222.73` + `$102.00`) | `27.84%` | Router overhead eats **45% of gross inference savings**! |
| Cheap baseline (`$0.30/$1.20`) + Fast ONNX (`$0.20` rtr) | `$450.00` | `$222.93` (`$222.73` + `$0.20`) | `50.46%` | Fast ONNX makes routing profitable even on low-cost tiers. |

---

## 3. Blocked & Unverified Experiments (Recorded Honestly)

| Experiment | Status | Reason Blocked / Unverified |
| :--- | :---: | :--- |
| **Live `gemini-decision-1` evaluation (`loom_eval`)** | **Blocked** | No `GEMINI_API_KEY` configured & no paid API invocation allowed without approval; live schema bug (`options` vs `criteria`, missing `.noul`) confirmed statically via official `google-genai` OpenAPI spec. |
| **Live `convaiinnovations/laya` 421M CPU/GPU re-run** | **Deferred** | No GPU on cloud VM; avoided downloading ~1.7 GB HF model weights + 4.58 GB `nvidia-*` CUDA wheels per cloud constraints. Prior CPU artifacts (`bench/results/eval_summary.json`) audited directly. |
| **Real cloud provider latency/cost benchmarks (OpenAI/Anthropic/vLLM)** | **Blocked** | Loom currently lacks real provider adapters/auth and no paid provider keys are authorized. |
| **Distributed multi-replica Redis Cluster / Sentinel soak test** | **Deferred** | Single-node 4-vCPU VM; requires M1/M4/M7 features first. |

---

## 4. Target Benchmarking Roadmap (Milestone 5)

1. **Data-Plane Matrix (Always Separate Cached vs. Uncached vs. Streaming):**
   - Cold cache, warming ramp, and warm cache across Zipf (`s=0.8, 1.0, 1.15`) and uniform distributions.
   - Realistic prompt-length distributions (log-normal 64 -> 32k tokens) and concurrent multi-turn conversations (5–20 turns).
   - Streaming TTFT, ITL, and end-to-end p50/p95/p99/p99.9 using compiled load generators (`oha` / Rust / Go — never single-process Python `httpx` or `ThreadingHTTPServer`).
   - Full-system resource accounting (`loom-proxy` + `loom_brain` + `redis` RSS & CPU cores) + 1-hour sustained soak test checking RSS growth & FD leaks.
2. **Chaos & Reliability Matrix (`mock-upstream` v2):**
   - Pre-first-byte `429`/`502`/`503` vs. mid-stream TCP reset vs. `200 OK` embedded error vs. stalled TTFT timeout vs. simultaneous multi-tier outage vs. Redis crash/recovery vs. `loom_brain` crash/recovery.
3. **Scientific Routing Quality Matrix (`loom_eval` v2):**
   - Held-out public downstream-quality datasets (`RouterBench`, `LLMRouterBench`, `GSM8K`, `HumanEval`, `MT-Bench`, `MMLU-Pro`) + multilingual/obfuscated prompt-injection suites (`BIPIA`, `TensorTrust`, `JailbreakBench`).
   - Metrics: Downstream Answer Quality (pass@1 / exact match / win rate), Area Under Quality–Cost Curve (AUQCC), severity-weighted strict under-routing rate, ECE/Brier calibration, 95% bootstrap CIs, and ablation studies.
