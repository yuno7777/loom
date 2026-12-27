# Loom Routing Intelligence & Inference Systems Research Roadmap

**Audit Commit SHA:** `2a69a333e0912cd8d2e6d6691bfe7683634a1984`  
**Core Thesis:** A larger decision model does **not** automatically yield a better inference router. End-to-end routing value is governed by the joint Pareto frontier of **downstream answer quality**, **total inference + routing expenditure**, and **end-to-end latency (TTFT + decision overhead)**.

---

## 1. Empirical Diagnosis of Loom's Current Routing Intelligence

Our audit of `python/loom_brain/`, `python/loom_eval/`, and `bench/results/eval_summary.json` revealed four fundamental flaws in the current routing stack:

1. **Cascade Degeneracy (`cascade` == `heuristic_only` at 46,856× Latency):**
   - In `bench/results/eval_summary.json`, `cascade` recorded **90.00% accuracy, 0.9022 Macro-F1, 16.67% under-routing, 100.00% injection recall, and $1,532.73/1M cost**—bit-for-bit identical to `heuristic_only`—while incurring **549.257 ms p50 / 2,061.700 ms p95** latency (vs. 0.020 / 0.044 ms for `heuristic_only`).
   - Even on `"What is the capital of Japan?"` (`frontend/src/data/benchmarks.ts:249-258`), Laya spent `497 ms` on CPU and still fell below `LOOM_LOCAL_CONFIDENCE_THRESHOLD=0.85`, discarding Laya's output (which had 0% frontier->small under-routing!) and reverting to `heuristic_fallback`!
2. **Severe Dataset Leakage & OOD Collapse:**
   - **25/30** `FRONTIER_REASONING_PROMPTS` and **35/40** `LOCAL_MEDIUM_PROMPTS` in `loom_eval/dataset.py` contain exact substring matches from `FRONTIER_KEYWORDS` / `MEDIUM_KEYWORDS` in `heuristics.py`.
   - On our clean 15-prompt out-of-distribution (OOD) test set without Loom's exact keyword list, `heuristics.py` collapsed from **90.0% -> 33.3% accuracy** with **100.0% frontier under-routing** and **100.0% medium under-routing**.
   - Conversely, a zero-weight pure-Python TF-IDF + L2 Logistic Regression evaluated via 5-fold stratified CV on Loom's dataset reached **98.18% accuracy (108/110)**, **0.00% strict under-routing**, at **0.049 ms p50 / 0.149 ms p95**, confirming the dataset is trivially separable and unsuited for serious router comparison.
3. **Broken Under-Routing & Uncalibrated Decision Metrics:**
   - `loom_eval/runner.py:79-82` only penalizes `frontier_reasoning -> local_small`, completely ignoring `frontier_reasoning -> local_medium` and `local_medium -> local_small`.
   - No downstream answer quality (e.g., pass@1, GSM8K exact match, MT-Bench/arena win rate) is measured—only agreement with handcrafted tier labels.
4. **Live Tier 2 (`gemini-decision-1`) Unverified & Contract-Broken:**
   - `gemini_engine.py:26` sends invalid `"options"` instead of `"criteria"`, `gemini_engine.py:153-158` never reads `NoulAnswer.noul`, and `_build_input` strips multimodal payloads before calling `gemini-decision-1` (whose real pricing is `$0.10 / 1M` input tokens with 0 output tokens and native image/audio/PDF support!).

---

## 2. Candidate Routing Architectures: Engineering & Experimental Comparison

| Candidate Architecture | Expected CPU p95 | GPU Needed? | Decision Cost / 1M Misses | Expected OOD Quality | Best Role in Loom |
| :--- | :---: | :---: | :---: | :--- | :--- |
| **A. Current Regex Heuristics (`heuristics.py`)** | `<0.05 ms` | No | `~$0.00` | Very Poor (33.3% OOD) | **Retire as classifier**; keep only deterministic structural gates (token length, multimodal, tool count). |
| **B. TF-IDF / Char n-gram + Structural Linear/GBDT** | `<0.3 ms` | No | `<$0.05` | Moderate (weak on semantic nuance) | **Stage 0 fast filter** for trivially easy/hard cases & zero-download fallback. |
| **C. Distilled Small Encoder / ONNX INT8 (`<30M–80M`, e.g., MiniLM / DeBERTa-xsmall / ModernBERT-base INT8)** | `3–12 ms` (Rust `ort`) | No (optional) | `<$0.30` | Strong on general text when trained on preference/quality data | **Primary Stage 1 Router** (in-proxy Rust ONNX or lightweight sidecar). |
| **D. Embedding + Matrix Factorization / Dual-Contrastive (`RouteLLM` / `RouterDC` / `EmbedLLM`)** | `5–15 ms` (local embedder) | Optional | `<$0.50` | Strong & **extensible to new models** via model embeddings | **Multi-model Tier Router** (handles N > 3 models cleanly without retraining from scratch). |
| **E. Laya 421M ModernBERT-large (`convaiinnovations/laya`)** | `1,680 ms` CPU / `~20–35 ms` GPU | **Yes (for low latency)** | `$37` CPU / `$4` GPU | Good zero-shot typed rubric; uncalibrated threshold at 0.85 | **Optional GPU Tier 1.5/2** or **teacher model** for distillation; NOT viable as CPU Tier 1. |
| **F. `gemini-decision-1` (`v1beta` Decisions API)** | `~150–400 ms` RTT | Cloud API | `~$50–$65` (`$0.10/1M` input) | Very High + native multimodal + calibrated `noul`/`choice` | **Authoritative Tier 2 Escalation** (only 10–20% ambiguous/multimodal/safety traffic -> `$5–$13/1M` blended!) + **Offline Teacher for Distillation**. |
| **G. Speculative Cascade (`AutoMix` / `FrugalGPT` / `NeMo Switchyard`)** | Variable (TTFT of small model) | No | Small-model tokens + verifier | Highest quality ceiling on hard prompts | **Research Track (M8)** for non-streaming/batch or high-stakes agent steps where small-model self-verification pays off. |
| **H. Contextual Bandit / Time-Decayed Digital-Twin (`LinUCB` / Thompson)** | `<1 ms` | No | `~$0.00` | Adapts online to drift & newly added models | **Research Track (M8)** layered atop Stage 1 embeddings + implicit production feedback. |

---

## 3. Testable Research Hypotheses & Experimental Protocol

### Hypothesis H1 — Fast-First Hierarchical Cascade Beats Always-Laya on Pareto Frontier
- **Claim:** Routing via *Stage 0 structural gates + Routing Cache -> Stage 1 quantized INT8 ONNX classifier (`<10 ms` CPU) with conformal selective abstention -> Stage 2 `gemini-decision-1` / GPU Laya on only the uncertain ~15–20% band* reduces p95 decision latency by **>100×** on CPU (`2,061 ms` -> `<20 ms` blended), cuts total decision compute cost by **>5×**, and reduces strict under-routing from **16.67% to <3%**.
- **Experiment:** Evaluate on held-out **RouterBench** + **LLMRouterBench** + multi-domain OOD suite (`GSM8K`, `HumanEval`, `MT-Bench`, `MMLU-Pro`), sweeping abstention threshold $\tau$ to plot **Quality vs. Total Cost (Inference + Router Compute)** and **p95 Latency** with 95% bootstrap confidence intervals (1,000 resamples).
- **Success Criterion:** Strictly dominates `heuristic_only`, `laya_local_only`, and current `cascade` on Area Under Quality-Cost Curve (AUQCC) and maintains $\ge 97\%$ of frontier answer quality at $\le 40\%$ of frontier cost.

### Hypothesis H2 — Conformal Calibration Guarantees Bounded Under-Routing Under Distribution Shift
- **Claim:** Replacing the static `local_confidence_threshold = 0.85` with **split conformal prediction** (and adaptive online conformal control, `ACI` / `AdaptNC`) over router nonconformity scores $s(x, y) = 1 - \hat{p}_{\text{calibrated}}(y \mid x)$ bounds severe under-routing (`expected > predicted`) at a user-specified risk level $\alpha \in [0.01, 0.10]$ even as prompt distributions shift from QA to coding or agentic reasoning.
- **Experiment:** Calibrate temperature scaling + conformal quantiles on calibration split ($n \ge 500$); test coverage and empirical under-routing violation rate under progressive domain shift (QA -> SQL/Code -> Math/Proofs).
- **Success Criterion:** Empirical under-routing violation stays within $\alpha \pm 0.02$ while routing at least 55% of requests to non-frontier tiers.

### Hypothesis H3 — Teacher Distillation (`gemini-decision-1` + `Laya`) Into `<30M` ONNX Router Preserves >95% Teacher Quality at <3 ms CPU
- **Claim:** Distilling calibrated probability distributions from `gemini-decision-1` and `Laya 421M` (trained via KL divergence + strictly proper scoring rules + asymmetric under-routing cost matrix) into a `<30M`-parameter multilingual encoder quantized to INT8 ONNX achieves within **2% Macro-F1** of the teacher on held-out routing benchmarks at **`<3 ms` p95 on 4 CPU cores** inside `loom-proxy` (zero Python hop).
- **Experiment:** Construct 10k+ multi-domain distillation dataset (using public prompts from `RouterBench` / `LMSYS-Chat` / `OpenAssistant` / `GSM8K` / `MBPP`, strictly split by topic cluster to prevent leakage); compare student architectures (`MiniLM-L6`, `DeBERTa-v3-xsmall`, `ModernBERT-base-INT8`, `FastText/BPE+MLP`).
- **Success Criterion:** Student INT8 ONNX model size `<40 MB`, CPU p95 `<5 ms`, within `2%` of teacher AUQCC.

### Hypothesis H4 — Joint Quality–Cost–KV-Cache-Affinity Optimization Outperforms Cache-Blind Model Routing on Multi-Turn Agent Traffic
- **Claim:** On multi-turn conversations and coding agents where system prompts + tool definitions + conversation history exceed 4,000 tokens, switching tiers mid-conversation forfeits a 75–90% provider prompt-cache read discount (and incurs a 1.25× cache-write penalty on Anthropic/OpenAI/Gemini) or triggers a full GPU prefill miss on `vLLM`/`SGLang`. Incorporating expected KV-cache hit savings directly into the routing utility function:
  $$U(m, r \mid x) = \lambda_Q \cdot \hat{Q}(m \mid x) - \lambda_C \cdot \widehat{\text{Cost}}(m, r \mid x, \text{prefix\_warmth}) - \lambda_L \cdot \widehat{\text{TTFT}}(m, r \mid x, \text{prefix\_warmth})$$
  reduces total multi-turn session spend by **15–35%** and TTFT by **30–60%** over cache-blind per-turn routing.
- **Experiment:** Simulate multi-turn Zipfian + agentic workloads against `mock-upstream` v2 (modeling KV-cache hit/miss prefill costs and provider cache write/read pricing) and validate on self-hosted `vLLM`/`SGLang` when GPU resources are available.

### Hypothesis H5 — Online Contextual Bandits (`LinUCB` / Digital-Twin State) Adapt Safely to New Models & Drift Without Offline Retraining
- **Claim:** Maintaining per-model, time-decayed capability posteriors updated from **implicit low-cost production signals** (tool-call JSON parse success, non-cancelled completions, user immediate-retry rate, upstream error/latency telemetry, plus periodic sampled LLM-as-judge audits) allows Loom to onboard a brand-new model (e.g., a newly released open-weight 14B model) and converge to near-optimal traffic allocation within 2,000 requests with bounded regret.
- **Experiment:** Replay `RouterBench` / `LLMRouterBench` streams with simulated model additions and quality regressions; compare static supervised router vs. $\epsilon$-greedy vs. `LinUCB` vs. Thompson Sampling with quality-floor safety constraints.

---

## 4. Phased Research Execution Plan

| Phase | Milestone | Focus | Requires GPU / Paid API? |
| :--- | :---: | :--- | :--- |
| **Phase R1: Fix & Calibrate** | M3 | Fix `gemini-decision-1` contract (`LOOM-SEC-002`, `LOOM-ML-002`), calibrate Laya confidence & fix under-routing metric (`LOOM-ML-001`, `LOOM-EVAL-001`), build Stage 0 structural router + routing cache (`LOOM-ML-004`, `LOOM-ML-006`). | Zero-key CPU (optional authorized Gemini key for live Tier 2 check). |
| **Phase R2: Scientific Eval** | M5 | Integrate `RouterBench` + `LLMRouterBench` + adversarial multilingual safety benchmarks (`LOOM-EVAL-002`, `LOOM-EVAL-003`) measuring downstream answer quality + Pareto frontiers + 95% CIs. | Offline cached model outputs from public benchmarks (`$0` API cost!). |
| **Phase R3: Distillation & Rust ONNX** | M3/M5 | Distill small `<30M` multilingual router -> INT8 ONNX -> embed via `ort` in `loom-proxy` (`LOOM-ML-005`, `LOOM-RES-005`). | Modest training GPU (1× T4/L4 for <1 hr) or CPU; inference is pure CPU. |
| **Phase R4: Conformal, KV-Joint & Bandits** | M8 | Conformal risk-controlled cascading (`LOOM-RES-001`), joint quality-cost-KV routing (`LOOM-RES-004`), online contextual bandits (`LOOM-RES-002`), speculative escalation (`LOOM-RES-003`). | Offline replay on public datasets (`$0`); optional GPU cluster for live `vLLM`/`SGLang` validation. |
