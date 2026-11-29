# Loom Security & Threat Model

## 1. Prompt-Injection Defense

Loom defends upstream inference tiers against direct and obfuscated prompt-injection attempts inside `loom_brain`:

- **Pre-Screening & Escalation:** `loom_brain/heuristics.py` scans both plain-text message content and decoded base64 payloads for override, system-prompt extraction, and jailbreak patterns. Any input exceeding `injection_probability_threshold` (`0.80`) bypasses Tier 1 and escalates to Tier 2.
- **Tier 2 Authoritative Check (`gemini-decision-1`):** When `GEMINI_API_KEY` is configured, `gemini-decision-1` evaluates `is_prompt_injection` (`type: "noul"`) alongside `routing_tier` in a single zero-output-token prefill pass. In Zero-Key Offline Mode, the deterministic heuristic guard enforces blocking (`100.00%` recall on the 10-prompt adversarial suite in `loom_eval`).
- **Enforcement:** When `blocked: true` and `block_on_prompt_injection: true`, `loom-proxy` rejects the request at the edge with HTTP `400 Bad Request` (`type: "policy_violation"`), `X-Loom-Tier: blocked`, and zero upstream token expenditure.

## 2. Cache-Poisoning & Isolation Controls

- **Cryptographic Keying (`blake3`):** Cache keys are derived over canonicalized messages (trimmed text, lowercased roles, deterministically sorted JSON keys), `model`, and `stream` mode (`loom:cache:full:<blake3>`), preventing whitespace/key-ordering evasion and non-streaming/SSE payload confusion.
- **Explicit Bypass:** Sensitive or tenant-isolated requests can send `X-Loom-Cache-Bypass: true` to skip both Redis lookup and write.
- **Blocked Responses Never Cached:** Prompt-injection blocks (`400`) and upstream errors (`429`/`5xx`) are never written to Redis.

## 3. Secret Handling & Hygiene

- `.env`, `.env.local`, and `.env.*.local` are strictly gitignored; only `.env.example` (with blank `GEMINI_API_KEY=`) is committed.
- `GEMINI_API_KEY` is never logged, returned in `/healthz` (only a boolean `gemini_configured` is exposed), or emitted in Prometheus metrics.
- `LOOM_ALLOW_TEST_HOOKS` should be set to `false` in production deployments to disable `X-Loom-Test-Force-Low-Confidence`.

## 4. Graceful Degradation & Availability

- **Redis Outage:** `loom-proxy` fails open, increments `loom_cache_errors_total`, and continues serving traffic via upstream tiers.
- **Control Plane Outage:** If `loom_brain` times out or returns `5xx`, `loom-proxy` degrades cleanly to Tier 3 (`safe_default_tier: local_medium`).
- **Upstream Outage / Rate Limits:** Per-tier circuit breakers open after `5` consecutive failures and automatically fail over along `failover_chain` with zero dropped requests.
