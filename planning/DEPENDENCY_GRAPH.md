# Loom Engineering Dependency Graph & Critical Path

**Audit Commit SHA:** `2a69a333e0912cd8d2e6d6691bfe7683634a1984` (`main`)

---

## 1. End-to-End Milestone & Workstream DAG

```mermaid
flowchart TD
    M0["M0: Baseline Verification & Contract Fixes"]
    M1A["M1a: Data-Plane P0 Correctness & Security"]
    M1B["M1b: Concurrency, Timeouts, Streaming & Lock-Free CB"]
    M2["M2: Real Provider Gateway & Measured Billing"]
    M3["M3: Routing Intelligence V2 (Fast-First + ONNX)"]
    M4["M4: Advanced Caching & KV-Affinity"]
    M5["M5: Research-Grade Evaluation & Chaos v2"]
    M6["M6: Ops Console, Lightweight SDK & Cloud-Native Infra"]
    M7["M7: Competitive Open-Source Release"]
    M8["M8: Advanced Research (Conformal, Bandits, Joint KV)"]

    M0 --> M1A
    M0 --> M3
    M1A --> M1B
    M1A --> M2
    M1B --> M2
    M1B --> M4
    M1B --> M5
    M2 --> M4
    M2 --> M5
    M2 --> M6
    M3 --> M5
    M3 --> M6
    M4 --> M5
    M4 --> M8
    M5 --> M7
    M5 --> M8
    M6 --> M7
```

---

## 2. Critical Path (Longest Blocking Chain to Production Release)

The **Critical Path** from current `main` (`2a69a33`) to a competitive `v0.2.0` / `v1.0-rc1` release runs through **Rust data-plane correctness -> Multi-tenant auth & caching -> Real provider adapters -> Accurate economics & evaluation -> Production packaging**:

1. `LOOM-RUST-001` (Preserve `ChatMessage` tool_calls/extra) + `LOOM-RUST-002` (Fix 4xx handling & caching) + `LOOM-SEC-001` (Safety before cache)
2. `LOOM-SEC-003` (Virtual API keys & tenant identity) -> unlocks `LOOM-CACHE-001` (Tenant/param cache keys), `LOOM-SEC-004` (Tenant-scoped cancellation), and `LOOM-COST-003` (Per-tenant budgets)
3. `LOOM-REL-001` & `LOOM-REL-002` (Safe SSE streaming & pre-first-byte failover) + `LOOM-RUST-003` (RAII `HalfOpenProbeGuard`) + `LOOM-COST-001` (Streaming usage accounting)
4. `LOOM-PROVIDER-001` (Provider Registry) -> `LOOM-PROVIDER-002` (OpenAI-compat, Anthropic, Gemini adapters) -> `LOOM-PROVIDER-004` (Capability/context-constrained failover)
5. `LOOM-COST-002` (Measured spend vs counterfactual savings) + `LOOM-CACHE-006` (Provider-native prompt caching)
6. `LOOM-EVAL-002` & `LOOM-EVAL-003` (Downstream quality benchmarks + Pareto curves) + `LOOM-EVAL-004` (Fixed load-test harness)
7. `LOOM-SEC-009` + `LOOM-INFRA-001` + `LOOM-INFRA-004` (Supply-chain hardening, lean CPU containers, signed release)

---

## 3. Detailed Task-Level Blocking Dependencies

```mermaid
flowchart LR
    subgraph P0_Core["P0 Correctness & Security Foundation"]
        R1["LOOM-RUST-001 (ChatMessage)"]
        R2["LOOM-RUST-002 (4xx/NoCache)"]
        R3["LOOM-RUST-003 (HalfOpen Guard)"]
        S1["LOOM-SEC-001 (Safety>Cache)"]
        S2["LOOM-SEC-002 (Gemini Schema)"]
        S3["LOOM-SEC-003 (Auth/Tenants)"]
        S4["LOOM-SEC-004 (Tenant Cancel)"]
        C1["LOOM-CACHE-001 (Cache Keys)"]
        C2["LOOM-CACHE-002 (No Trim)"]
        REL1["LOOM-REL-001 (SSE Cache Valid)"]
        REL2["LOOM-REL-002 (Pre-1st-Byte FO)"]
        COST1["LOOM-COST-001 (SSE Usage)"]
        ML1["LOOM-ML-001 (Cascade Calib)"]
        ML2["LOOM-ML-002 (Multimodal Input)"]
        E1["LOOM-EVAL-001 (UnderRoute Fix)"]
    end

    S3 --> C1
    S3 --> S4
    S3 --> COST3["LOOM-COST-003 (Tenant Budgets)"]
    S3 --> S8["LOOM-SEC-008 (Rate Limit/SSRF)"]
    R1 --> C1
    R1 --> P2["LOOM-PROVIDER-002 (Adapters)"]
    R2 --> REL2
    R3 --> R5["LOOM-RUST-005 (Lock-Free CB)"]
    R5 --> P6["LOOM-PROVIDER-006 (EWMA LB)"]
    C1 --> C4["LOOM-CACHE-004 (Single-Flight)"]
    C1 --> C5["LOOM-CACHE-005 (L1 Moka)"]
    C2 --> C3["LOOM-CACHE-003 (Prefix/Pipe)"]
    C3 --> C6["LOOM-CACHE-006 (Prompt Cache)"]
    C3 --> C7["LOOM-CACHE-007 (KV Affinity)"]
    REL1 --> COST1
    REL2 --> REL4["LOOM-REL-004 (Retry Budgets)"]
    P1["LOOM-PROVIDER-001 (Registry)"] --> P2
    P2 --> P3["LOOM-PROVIDER-003 (Err Norm)"]
    P2 --> P4["LOOM-PROVIDER-004 (Cap Routing)"]
    P2 --> C6
    COST1 --> COST2["LOOM-COST-002 (Measured Cost)"]
    P2 --> COST2
    COST2 --> COST3
    S2 --> ML2
    S2 --> E5["LOOM-EVAL-005 (Live Gemini)"]
    ML1 --> ML4["LOOM-ML-004 (Fast-First)"]
    ML3["LOOM-ML-003 (Brain Cfg/Lock)"] --> ML4
    ML4 --> ML5["LOOM-ML-005 (ONNX/Rust ort)"]
    ML4 --> ML6["LOOM-ML-006 (Route Cache)"]
    ML5 --> RES5["LOOM-RES-005 (Distillation)"]
    ML4 --> ML7["LOOM-ML-007 (Conformal)"]
    ML7 --> RES1["LOOM-RES-001 (Shift Conformal)"]
    E1 --> E2["LOOM-EVAL-002 (RouterBench)"]
    E2 --> E3["LOOM-EVAL-003 (Pareto Quality)"]
    E3 --> RES2["LOOM-RES-002 (Bandits)"]
    C7 --> RES4["LOOM-RES-004 (Joint KV Route)"]
```

---

## 4. Parallel Execution Workstreams (Maximum Team / Multi-Agent Throughput)

Once M0 finishes (Day 2), **5 independent workstreams** can proceed concurrently with minimal merge conflict:

| Workstream | Owner Role | Independent Task Sequence | Merge Touchpoints |
| :--- | :--- | :--- | :--- |
| **WS-A: Rust Core Data Plane** | Rust Systems Engineer | `LOOM-RUST-001` -> `002` -> `003` -> `005` -> `006` -> `007` -> `008` -> `009` -> `010` -> `LOOM-REL-001..004` | `rust/loom-proxy/src/{proxy,circuit_breaker,types,main}.rs` |
| **WS-B: Caching & Chaos** | Distributed Systems Engineer | `LOOM-CACHE-002` -> `001` -> `003` -> `004` -> `005` -> `007`; `LOOM-REL-005` (`mock-upstream` Chaos v2) | `rust/loom-proxy/src/cache.rs`, `rust/mock-upstream/` |
| **WS-C: ML Control Plane & Eval** | ML Systems Researcher | `LOOM-SEC-002` + `LOOM-ML-002` -> `LOOM-ML-001` -> `003` -> `004` -> `005` -> `006` -> `007`; `LOOM-EVAL-001` -> `002` -> `003` -> `004` | `python/loom_brain/`, `python/loom_eval/`, `bench/` |
| **WS-D: Security, SDK & Infra** | Security / Platform Engineer | `LOOM-SEC-005` + `006` -> `003` -> `004` -> `007` -> `008` -> `009`; `LOOM-SDK-001` -> `002`; `LOOM-INFRA-001` -> `002` -> `003` -> `004` | `deploy/`, `python/loom_sdk/`, Dockerfiles, CI |
| **WS-E: Ops Console & OSS** | Frontend / DX Engineer | `LOOM-OSS-001` -> `LOOM-UI-001` -> `002` -> `003` -> `004` -> `LOOM-OSS-002` | `frontend/`, `docs/`, root OSS files |

*(Workstream **WS-F: Multi-Provider Adapters** — `LOOM-PROVIDER-001..007` + `LOOM-COST-001..004` — begins right after `LOOM-RUST-001` & `LOOM-RUST-002` land in M1a.)*
