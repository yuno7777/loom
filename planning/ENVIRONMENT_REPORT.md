# Cloud Execution Environment Report

**Audit Date:** 2026-12-27  
**Repository:** `https://github.com/yuno7777/loom`  
**Default Branch:** `main`  
**Pinned Audit Commit SHA:** `2a69a333e0912cd8d2e6d6691bfe7683634a1984` (matches `origin/main`)  

---

## 1. Hardware & System Specifications

| Resource | Specification |
| :--- | :--- |
| **OS / Kernel** | Linux `devbox` `6.18.65 #1-DevBox SMP PREEMPT_DYNAMIC x86_64 GNU/Linux` (Ubuntu 24.04) |
| **CPU** | Intel(R) Xeon(R) CPU @ 2.30 GHz — **4 vCPUs** (4 cores, 1 thread/core, 1 socket) |
| **Memory** | **15 GiB RAM** (~15 GiB available at audit start) + 8.0 GiB swap |
| **Storage** | 98 GiB overlay filesystem (**85 GiB available**, 9% used) |
| **GPU** | **None** (`nvidia-smi` unavailable; CPU-only cloud VM) |
| **Network** | Outbound access to GitHub, Crates.io, PyPI, npm, Docker Hub, and web search verified |

---

## 2. Installed Toolchain & Runtime Verification

| Tool | Installed Version | Verification Status |
| :--- | :--- | :--- |
| **Rust / Cargo** | `rustc 1.100.0 (0ef1bc386 2026-11-09)` / `cargo 1.100.0` | Verified (`cargo fmt`, `cargo clippy`, `cargo test` 13/13 pass, `--release` build pass) |
| **Python / `uv`** | `Python 3.12.16` / `uv 0.13.9` | Verified (`uv lock --check` in sync; `ruff` + `pytest` 17/17 non-slow tests pass) |
| **Node.js / npm** | `Node v22.23.5` / `npm 12.2.2` | Verified (`npm ci`, `npm run build`, `npx astryx doctor` 25/25 pass; CI uses Node 24) |
| **Docker** | `Docker 29.10.0` (daemon **RUNNING**) | Verified (`docker compose config` valid; `redis:7-alpine` container verified & cleaned up) |
| **Go** | Preinstalled | Used for compiled keep-alive benchmark harness (`scratch/bench_go.go`) |
| **`oha` / `wrk` / `redis-server`** | **Not preinstalled** on host | Redis ran cleanly via ephemeral Docker `redis:7-alpine`; compiled Go client replaced `oha` |

---

## 3. Baseline Verification Matrix (Zero-Key Offline Mode)

| Check | Command | Outcome | Notes |
| :--- | :--- | :---: | :--- |
| Rust formatting | `cargo fmt --all -- --check` | **PASS** | Clean |
| Rust clippy | `cargo clippy --workspace --all-targets -- -D warnings` | **PASS** | 3 Cargo manifest warnings (`unused authors`, unused `thiserror`, unused `tokio-stream`); `serde_yaml` deprecated |
| Rust unit + integration tests | `cargo test --workspace` | **PASS (13/13)** | 6 `loom-proxy` unit + 5 `proxy_integration` + 2 `mock-upstream` unit |
| Rust release build | `cargo build --workspace --release` | **PASS** | `loom-proxy` 11 MB, `mock-upstream` 3.6 MB (unstripped) |
| Python lock check | `uv lock --check` | **PASS** | In sync, **but** locks 15 `nvidia-*` CUDA wheels (`4.58 GB`) + `torch` (`7.16 GB`) across Linux wheels |
| Python lint | `ruff check .` | **PASS** | Clean |
| Python offline tests | `pytest -v -m "not slow_download"` | **PASS (17/17, 1 deselected)** | Ran via lightweight ephemeral `uv run --no-project` avoiding 4+ GB CUDA wheel download |
| Frontend install & build | `npm ci && npm run build` | **PASS** | Single 1,617.41 kB (506.19 kB gzip) JS chunk; `npm audit`: 0 prod / 4 high dev vulns (`domutils`) |
| Astryx doctor | `npx astryx doctor` | **PASS (25/25)** | 0 warnings, 0 failures |
| Docker Compose validation | `docker compose -f deploy/docker-compose.yml config --quiet` | **PASS** | Valid YAML |

---

## 4. Environmental Blockers & Constraints

1. **No GPU Attached:** Cannot benchmark `convaiinnovations/laya` CUDA latency (`~20–35 ms` expected on T4/L4) or run local `vLLM`/`SGLang` GPU inference or fine-tune/distill student models on GPU in this VM.
2. **No Authorized Paid API Keys:** `GEMINI_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` are intentionally unset; live `gemini-decision-1` and commercial provider evaluations are blocked pending user authorization/credentials.
3. **Large ML Weights & CUDA Wheels Avoided:** Skipped `test_laya_engine_real_model_inference` (`@pytest.mark.slow_download`, ~1.7 GB HF weights) and full `uv sync --frozen` (which would download ~3–4 GB of `torch` + `nvidia-*` CUDA 13 libraries on CPU Linux) per audit constraints.
4. **4-vCPU Hardware Ceiling:** Scaled data-plane benchmarks on 4 vCPUs (co-hosting proxy, Redis, mock upstream, and client) cannot be compared directly 1:1 with the 16-thread i7-13620H Windows laptop baseline without normalizing for core count and Linux vs. WSL2 networking.
5. **Workspace Persistence:** This VM (`/home/antigravity/yuno7777/loom`) persists across pauses/resumes of this conversation (not shared across separate conversations). All 13 `planning/` deliverables are stored in **both** `/home/antigravity/yuno7777/loom/planning/` AND mirrored to the conversation's artifact storage (`/home/antigravity/.gemini/jetski/brain/v1/default/jetski_remote_agents_3p_devbox/39175fd2-67bf-4545-881b-dcdd17fdfdd1/planning/`) with a portable `.tar.gz` export archive.
