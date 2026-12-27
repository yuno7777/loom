# Loom Testing Strategy

Loom enforces quality across five layers of verification, all runnable offline with zero paid API keys.

## 1. Unit & Contract Tests

- **Rust (`cargo test --workspace`):**
  - `mock-upstream/src/chaos.rs`: Verifies deterministic seeded PRNG fault rates (`35%` `429`, `15%` `502` within statistical tolerance) and primary-tier scoping for `X-Mock-Force-Status`.
  - `loom-proxy/src/cache.rs`: Verifies `blake3` key determinism, whitespace/role normalization, stream-flag separation, and multi-turn prefix key sharing.
  - `loom-proxy/src/circuit_breaker.rs`: Verifies `Closed -> Open -> HalfOpen -> Closed` state transitions and `half_open_max_probes` concurrency bounds.
  - `loom-proxy/src/cancel.rs`: Verifies session-scoped stale request-ID cancellation and non-destructive drop semantics.
  - `loom-proxy/src/config.rs`: Verifies `${VAR:-default}` YAML expansion and `X-Loom-Cost-Saved-Usd` accounting.
- **Python (`cd python && uv run pytest -v`):**
  - `tests/test_heuristics.py`: Tier classification, multimodal detection, and direct/base64 prompt-injection blocking.
  - `tests/test_laya_engine.py`: Mocked `laya` parsing plus a `@pytest.mark.slow_download` real `convaiinnovations/laya` weight inference test.
  - `tests/test_gemini_engine.py`: `gemini-decision-1` `v1beta` contract test (`routing_tier` + `is_prompt_injection`), zero-key offline fallback, and upstream API error degradation.
  - `tests/test_cascade_api.py`: FastAPI `TestClient` tests for `/healthz`, `/readyz`, Tier 1 fast path, Tier 2 low-confidence/multimodal escalation, and Tier 3 safe default.
  - `tests/test_sdk.py`: `respx`-mocked sync/async JSON and SSE streaming tests verifying all 5 `X-Loom-*` headers.

## 2. Rust Integration Tests (`rust/loom-proxy/tests/proxy_integration.rs`)

Using `wiremock` and `tower::ServiceExt::oneshot`, tests the full Axum router end-to-end:
- Cache MISS -> Cache HIT -> multi-turn prefix hit metric increment.
- Automatic `429`/`502` tier failover returning `200 OK` and incrementing `loom_failover_total`.
- SSE streaming passthrough and cached SSE replay.
- Stale request-ID cancellation returning `499` for superseded in-flight requests.
- Tier 3 safe default on `loom_brain` `503` and `400` policy block on prompt injection.

## 3. Live End-to-End Verification

Boot Redis, `mock-upstream`, `loom_brain`, and `loom-proxy` locally to validate all runtime paths: cache miss, cache hit, SSE streaming, forced `429`/`502` failover (when `LOOM_ALLOW_TEST_HOOKS=true`), low-confidence + multimodal escalation, live `loom_sdk`, and Prometheus `/metrics`.

## 4. Deterministic \$0 Chaos & Multi-Million Request Load Testing

`mock-upstream` replaces paid LLM APIs with deterministic YAML-configured latency and fault injection (`configs/chaos_profile.yaml`), enabling multi-million request throughput tests and 50,000-request chaos-failover tests at \$0.00 API cost.

## 5. CI Enforcement (`.github/workflows/ci.yml`)

Every push and pull request runs four parallel jobs:
- `rust-ci`: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- `python-ci`: `uv sync --frozen`, `uv run ruff check .`, `uv run pytest -v -m "not slow_download"`.
- `frontend-ci`: `npm ci`, `npm run build`, `npx astryx doctor`.
- `docker-build`: `docker compose -f deploy/docker-compose.yml config --quiet` and `docker compose -f deploy/docker-compose.yml build`.
