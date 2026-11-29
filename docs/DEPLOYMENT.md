# Loom Deployment Guide

## 1. One-Command Zero-Key Docker Compose Stack

No API keys are required. From the repository root:

```bash
cp .env.example .env
docker compose -f deploy/docker-compose.yml up -d --build
```

Services exposed locally:
- **Loom Proxy:** `http://127.0.0.1:8080` (`/v1/chat/completions`, `/healthz`, `/metrics`)
- **Loom Brain:** `http://127.0.0.1:8000` (`/v1/decide`, `/healthz`, `/readyz`)
- **Mock Upstream:** `http://127.0.0.1:8081` (`/v1/chat/completions`, `/admin/profile`)
- **Redis:** `127.0.0.1:6379`
- **Prometheus:** `http://127.0.0.1:9090`
- **Grafana:** `http://127.0.0.1:3000` (anonymous viewer enabled; admin login `admin` / `loom-admin`; pre-provisioned dashboard: **Loom Inference Router Overview**)

To tear down cleanly:

```bash
docker compose -f deploy/docker-compose.yml down
```

## 2. Enabling Live Tier 2 (`gemini-decision-1`)

Set `GEMINI_API_KEY` in `.env` (gitignored) or your shell environment before starting `loom-brain`:

```bash
export GEMINI_API_KEY="your-gemini-api-key"
docker compose -f deploy/docker-compose.yml up -d
```

When `GEMINI_API_KEY` is non-empty, `loom_brain` initializes `google.genai.Client(api_key=..., http_options={"api_version": "v1beta"})` and routes low-confidence, multimodal, and suspected prompt-injection requests to `gemini-decision-1`. If the key is blank or an upstream Gemini error occurs, `loom_brain` automatically falls back to `heuristic_fallback`.

## 3. Bare-Metal `--release` Deployment (Peak Throughput)

For bare-metal benchmarking or low-latency local execution:

```bash
cargo build --workspace --release
docker compose -f deploy/docker-compose.yml up -d redis

# Terminal 1: Mock upstream
./target/release/mock-upstream

# Terminal 2: Loom Brain (uses local HF cache + auto GPU/CPU detection)
cd python && uv run uvicorn loom_brain.app:app --host 127.0.0.1 --port 8000

# Terminal 3: Loom Proxy
./target/release/loom-proxy
```

## 4. GPU vs. CPU Configuration for `convaiinnovations/laya`

- `LOOM_DEVICE=auto` (default) selects `cuda` if `torch.cuda.is_available()`, then `mps`, then `cpu`.
- On CPU-only hosts, `convaiinnovations/laya` (421M ModernBERT-large) runs at ~502 ms p50 per cache miss; `LayaEngine.load()` executes a startup warmup pass before `/readyz` returns `200`, and `brain_timeout_ms: 5000` in `configs/routing_policy.yaml` prevents spurious CPU timeouts.
- For sub-20 ms Tier 1 decision latency in production, install a CUDA-enabled PyTorch wheel and mount the host GPU into `loom-brain`.

## 5. Environment Variable Reference

| Variable | Default | Description |
| :--- | :--- | :--- |
| `GEMINI_API_KEY` | `""` | Optional Google AI Studio key for live Tier 2 `gemini-decision-1`. |
| `LOOM_BRAIN_URL` | `http://127.0.0.1:8000` | Base URL for `loom_brain`. |
| `LOOM_REDIS_URL` | `redis://127.0.0.1:6379` | Redis connection string for prefix-aware caching. |
| `LOOM_UPSTREAM_URL` | `http://127.0.0.1:8081` | Base URL expanded into `configs/routing_policy.yaml`. |
| `LOOM_PROXY_PORT` | `8080` | HTTP port for `loom-proxy`. |
| `LOOM_UPSTREAM_PORT` | `8081` | HTTP port for `mock-upstream`. |
| `LOOM_BRAIN_PORT` | `8000` | HTTP port for `loom_brain`. |
| `LOOM_LOCAL_CONFIDENCE_THRESHOLD` | `0.85` | Minimum Tier 1 `laya_local` confidence before Tier 2 escalation. |
| `LOOM_ROUTING_POLICY_PATH` | `configs/routing_policy.yaml` | Path to tier pricing, failover chains, and circuit breaker policy. |
| `LOOM_CHAOS_PROFILE_PATH` | `configs/chaos_profile.yaml` | Path to `mock-upstream` deterministic chaos profiles. |
| `LOOM_DEVICE` | `auto` | Inference device for `convaiinnovations/laya` (`auto`, `cuda`, `mps`, `cpu`). |
| `LOOM_ALLOW_TEST_HOOKS` | `true` | Enables `X-Loom-Test-Force-Low-Confidence` test header (set `false` in production). |
| `RUST_LOG` | `info,loom_proxy=info,mock_upstream=info` | Tracing filter (`warn` recommended for load tests). |
