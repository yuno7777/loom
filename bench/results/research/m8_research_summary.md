# Milestone 8 Research Frontier — Experimental Results

Generated: `2026-12-27T18:00:17.185179+00:00` (zero-key offline reproducible runs)

## 1. Guardrailed Semantic Cache (`LOOM-CACHE-008`)
- Benign paraphrase hit rate: **100.0%**
- Adversarial numeric/code/temporal false-hit rate: **0.0%** (all blocked by deterministic guardrails)

## 2. Adaptive Conformal Inference under Distribution Shift (`LOOM-RES-001`)
- Static threshold post-shift under-routing: **11.33%**
- Online ACI post-shift under-routing (target <= 5.0%): **7.33%**

## 3. Online LinUCB Contextual Bandit + Digital Twin (`LOOM-RES-002`)
- Early mean regret (rounds 1–100): **0.046** -> Late mean regret (rounds 301–450): **0.0098** (**78.7%** regret reduction)
- Late bandit reward **0.8269** vs Always-Frontier **0.6615** (Oracle: **0.8367**)

## 4. Speculative Small-Model Escalation vs Upfront Fast-First (`LOOM-RES-003`)
- Upfront Fast-First: Quality **0.9199**, Savings **39.8%**, Mean Latency **318.3 ms**
- Speculative AutoMix Sweep:
  - `tau=0.72`: Quality **0.9248**, Savings **39.24%**, Mean Latency **371.2 ms**, Escalation **66.7%**
  - `tau=0.8`: Quality **0.9248**, Savings **39.24%**, Mean Latency **371.2 ms**, Escalation **66.7%**
  - `tau=0.88`: Quality **0.9249**, Savings **39.22%**, Mean Latency **374.0 ms**, Escalation **68.0%**

## 5. Joint Multi-Objective Lagrangian Router (`LOOM-RES-004`)
- **Always Frontier (Quality-Only)**: Quality=0.95, Cost=$0.006500/req, Latency=540.0 ms, SLO Violation=100.0%, KV Affinity=0.0%
- **Always Small (Cost-Only)**: Quality=0.5584, Cost=$0.000050/req, Latency=64.1 ms, SLO Violation=0.0%, KV Affinity=18.7%
- **Lagrangian (Quality+Cost+SLO, no KV)**: Quality=0.8033, Cost=$0.000231/req, Latency=149.2 ms, SLO Violation=0.0%, KV Affinity=38.0%
- **Lagrangian Joint (Quality+Cost+SLO+KV)**: Quality=0.8033, Cost=$0.000231/req, Latency=149.2 ms, SLO Violation=0.0%, KV Affinity=38.0%

## 6. Distilled INT8 Student Router (`LOOM-RES-005`)
- Student size: **12,636 bytes** (12,483 params), OOD INT8 Accuracy: **96.67%** (FP32/INT8 agreement: **100.00%**), CPU p95: **0.8482 ms**
