# Loom API Specification

## 1. `loom-proxy` (Default Port `8080`)

### `POST /v1/chat/completions`
OpenAI-compatible chat completion endpoint supporting both non-streaming JSON (`"stream": false`) and Server-Sent Events (`"stream": true`).

#### Optional Request Headers
| Header | Values | Behavior |
| :--- | :--- | :--- |
| `X-Loom-Cache-Bypass` | `true` \| `1` | Skips Redis lookup and write (`X-Loom-Cache: BYPASS`). |
| `X-Loom-Session-Id` | string | Enables stale request-ID cancellation; a newer request with the same session ID aborts any prior in-flight request (`499`). |
| `X-Request-Id` | string (UUID) | Caller-supplied request identifier (auto-generated UUIDv4 if omitted). |
| `X-Loom-Test-Force-Low-Confidence` | `true` \| `1` | Test hook (when `LOOM_ALLOW_TEST_HOOKS=true`) forcing Tier 1 -> Tier 2 escalation. |
| `X-Mock-Force-Status` | `429` \| `502` | Forwarded to `mock-upstream` for deterministic primary-tier fault injection. |

#### Mandatory Response Headers (Every Response)
| Header | Format / Enum | Description |
| :--- | :--- | :--- |
| `X-Loom-Cache` | `HIT` \| `MISS` \| `BYPASS` | Full-response Redis cache status. |
| `X-Loom-Tier` | `local_small` \| `local_medium` \| `frontier_reasoning` \| `blocked` \| `cancelled` | Final inference tier that served (or blocked) the request. |
| `X-Loom-Decision-Source` | `laya_local` \| `gemini_decision_1` \| `heuristic_fallback` \| `safe_default` \| `cache` | Decision engine that produced the routing outcome. |
| `X-Loom-Latency-Ms` | float (3 decimals, e.g. `0.788`) | Loom proxy + routing overhead in milliseconds (excludes upstream token generation time on cache misses). |
| `X-Loom-Cost-Saved-Usd` | float (6 decimals, e.g. `0.000278`) | `max(0.0, baseline_frontier_cost - actual_tier_cost)`; equals full baseline cost on `X-Loom-Cache: HIT`. |

#### Error Responses
- `400 Bad Request`: Prompt injection blocked (`{"error": {"type": "policy_violation", "injection_probability": ...}}`, `X-Loom-Tier: blocked`).
- `499 Client Closed Request`: Request cancelled because a newer request arrived for the same `X-Loom-Session-Id`.
- `502 Bad Gateway`: All tiers in `failover_chain` failed or have open circuits (`{"error": {"type": "upstream_unavailable"}}`).

### `GET /healthz`
Returns `200 OK`:
```json
{
  "status": "ok",
  "redis_connected": true,
  "circuit_breakers": {
    "local_small": "closed",
    "local_medium": "closed",
    "frontier_reasoning": "closed"
  }
}
```

### `GET /metrics`
Returns Prometheus text exposition format (`text/plain; version=0.0.4; charset=utf-8`) with:
- `loom_requests_total{tier, decision_source, cache_status, status_code}`
- `loom_proxy_overhead_ms` (histogram)
- `loom_cache_hits_total`, `loom_cache_misses_total`, `loom_prefix_cache_hits_total`, `loom_cache_errors_total`
- `loom_failover_total{from_tier, to_tier, reason}`
- `loom_circuit_breaker_state{tier}` (`0=closed`, `1=open`, `2=half_open`)
- `loom_stale_requests_cancelled_total`
- `loom_cost_saved_usd_total`
- `loom_inflight_requests`

---

## 2. `loom_brain` (Default Port `8000`)

### `POST /v1/decide`
Request:
```json
{
  "messages": [{"role": "user", "content": "What is the capital of Japan?"}],
  "has_multimodal": false,
  "request_id": "optional-uuid",
  "force_low_confidence": false
}
```
Response:
```json
{
  "tier": "local_small",
  "decision_source": "laya_local",
  "confidence": 0.91,
  "blocked": false,
  "injection_probability": 0.0,
  "latency_ms": 14.25,
  "escalated": false,
  "escalation_reason": null
}
```

### `GET /healthz` & `GET /readyz`
- `/healthz`: Always returns `200 OK` with `{"status":"ok","laya_loaded":bool,"gemini_configured":bool,"device":"cpu|cuda|mps"}`.
- `/readyz`: Returns `200 OK` only after `convaiinnovations/laya` weights are loaded and warmed up (`503` otherwise).

---

## 3. `mock-upstream` (Default Port `8081`)

- `POST /v1/chat/completions`: OpenAI-compatible deterministic chaos simulator supporting `stream: false` and `stream: true` SSE token streaming driven by `configs/chaos_profile.yaml`.
- `GET /healthz`: Returns `{"status":"ok","active_profile":"normal|load_bench|chaos_failover"}`.
- `POST /admin/profile`: Hot-switches active chaos profile with `{"profile": "load_bench"}`.

---

## 4. Enterprise & Wave 1–4 Endpoints (`loom-proxy` v0.4 / v0.5)

| Endpoint | Role | Description |
| :--- | :--- | :--- |
| `POST /v1/responses` | Inference | OpenAI Responses API supporting JSON and incremental SSE streaming (`response.created`, `response.output_text.delta`, `response.completed`). |
| `POST /v1/mcp/tools/list` | Inference | Guardrailed MCP Gateway tool discovery enforcing SSRF checks and tenant allowlists. |
| `POST /v1/mcp/tools/call` | Inference | Guardrailed MCP tool invocation with indirect prompt-injection quarantine and egress secret redaction. |
| `GET /admin/keys` | Admin | Lists redacted virtual key metadata (never exposes secrets or SHA-256 digests) and SQLite WAL persistence status. |
| `POST /admin/keys/rotate` / `revoke` | Admin | Zero-downtime key provisioning/rotation and immediate revocation persisted to SQLite WAL (`LOOM_STATE_DB_PATH`) and Redis distributed sync. |
| `GET /admin/policy/history` | Metrics | Lists durable SQLite WAL routing policy YAML revision history. |
| `GET /admin/research/stats` | Metrics | Live telemetry for ACI conformal risk, LinUCB bandit, Lagrangian SLA duals, and guardrailed semantic cache. |
| `GET/POST /admin/router/weights` | Metrics / Admin | Inspect or atomically hot-swap global / per-tenant embedded INT8 routing student weights via `ArcSwap` / `DashMap`. |

### Additional v0.4 / v0.5 Headers
- Request: `X-Loom-Speculative: true` (opt-in speculative small-model draft + deterministic verifier), `X-Loom-Min-Tier`, `X-Loom-Region`, `traceparent`.
- Response: `X-Loom-Speculative: DRAFT_ACCEPTED | ESCALATED`, `X-Loom-Retry-Wasted-Usd`, `X-Loom-Cache-Layer: L1 | L2`, `X-Loom-Tool-Quarantine: active`, `traceparent`.

