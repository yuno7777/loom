# ADR-001: Rust Data Plane & Python Control Plane Separation

## Status
Accepted

## Context
An LLM inference router sits on the critical path of every client request (HTTP JSON and long-lived SSE streams) while also needing access to modern ML ecosystems (`convaiinnovations/laya`, PyTorch, `transformers`, `google-genai`) for intelligent routing decisions. Running both responsibilities in a single Python process introduces GIL contention, GC tail-latency spikes, and high memory overhead under high connection concurrency.

## Decision
Split Loom into two decoupled services:
- **Data Plane (`rust/loom-proxy`):** Rust + Axum 0.8 + Tokio handles all ingress HTTP/SSE connections, Redis caching, circuit breakers, request cancellation, and Prometheus `/metrics`.
- **Control Plane (`python/loom_brain`):** Python 3.12+ + FastAPI runs the 3-tier decision cascade (`convaiinnovations/laya` + `gemini-decision-1` + heuristics) behind `POST /v1/decide` with a bounded timeout (`brain_timeout_ms`) and Tier 3 safe-default fallback.

## Consequences
- **Positive:** Cache-hit traffic never crosses into Python. Measured on an Intel i7-13620H, `loom-proxy` sustains **21,086.69 RPS** across 2,000,000 requests with **22.29 MB** peak RSS and **0.845 ms** p50 proxy overhead on Zipfian traffic.
- **Positive:** Control-plane crashes or restarts never drop data-plane traffic (`loom-proxy` degrades cleanly to Tier 3 `local_medium`).
- **Trade-off:** Adds one localhost/cluster HTTP hop (`POST /v1/decide`) on cache misses and requires maintaining two toolchains (Cargo + `uv`).

## Alternatives Considered
- **Pure Python (FastAPI + uvicorn):** Simpler single-language deployment, but cannot sustain 20k+ RPS at ~22 MB RSS or provide deterministic zero-GC SSE cancellation.
- **Pure Rust (ONNX/Candle in-process):** Eliminates the control-plane hop, but forfeits first-class `laya` and `google-genai` SDK support and slows iteration on routing models.
