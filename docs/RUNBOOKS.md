# Loom Production SRE Runbooks

Operational playbooks for diagnosing, mitigating, and recovering from production incidents on the Loom Inference Gateway (`loom-proxy`, `loom_brain`, and Redis L2 cache).

---

## 1. Redis L2 Outage or High Latency

**Alert:** `LoomRedisCacheErrors` or elevated `loom_proxy_overhead_ms` p99.

**Expected Behavior (Fail-Open):**
- `loom-proxy` enforces strict bounded Redis connect (`200 ms`) and command (`50 ms`) timeouts.
- L1 in-process TinyLFU cache continues serving hot prompts with zero Redis dependency.
- A background auto-reconnect loop retries Redis automatically with exponential backoff (`1s → 30s`).

**Action Steps:**
1. Verify `GET /healthz` (`redis_connected: false`) and `GET /admin/providers/health`.
2. Inspect Redis memory saturation (`INFO memory`) and eviction policy (`allkeys-lru` required).
3. If Redis Sentinel/Cluster failed over to a new primary, verify DNS/service resolution — `loom-proxy` reconnects automatically without pod restart.

---

## 2. `loom_brain` Control-Plane Outage or Timeout Storm

**Alert:** Elevated `decision_source="safe_default"` in `loom_requests_total`.

**Expected Behavior:**
- `loom-proxy` fails over to Tier 3 `safe_default_tier` (`local_medium`) within `brain_timeout_ms`.
- Safe-default responses are **never cached**, preventing degraded routing decisions from poisoning cache keys.
- In `balanced_prod` or `strict_regulated` `degraded_security_mode`, the Rust edge guard screens all prompts locally so prompt-injection protection never drops to zero.

**Action Steps:**
1. Check `GET http://loom-brain:8000/readyz` and `GET /healthz`.
2. If `loom_brain` is overloaded, scale its HPA independently (`kubectl scale deploy/loom-brain --replicas=N`) or temporarily enable zero-hop embedded Rust routing (`LOOM_EMBEDDED_ROUTER=true`) via rolling update.

---

## 3. Upstream Provider Outage / Circuit Breaker Open

**Alert:** `LoomCircuitBreakerOpen` or `LoomRetryBudgetExhausted`.

**Action Steps:**
1. Query `GET /admin/providers/health` to identify open circuits, cooled-down endpoints, or GPU-saturated vLLM/SGLang replicas (`gpu_kv_cache_usage >= 0.90`).
2. Verify failover chain health (`local_small -> local_medium -> frontier_reasoning`) — healthy fallback tiers carry traffic automatically while `RetryBudget` prevents retry storms.
3. To permanently drain a degraded upstream without restarting pods, edit `routing_policy.yaml`, validate with `POST /admin/policy/validate`, and apply atomically via `POST /admin/reload` (or `kill -HUP <pid>`).

---

## 4. Bad Routing Policy Reload / Immediate Rollback

**Expected Behavior:**
- Invalid YAML or broken tier/baseline references are rejected (`HTTP 422`) before swapping `ArcSwap`, leaving active traffic completely untouched.

**Action Steps:**
1. Re-post the last known-good YAML to `POST /admin/reload` with an Admin Bearer key.
2. Confirm `GET /admin/policy` reflects the expected `version` and `loom_config_reloads_total` incremented.

---

## 5. Compromised Tenant API Key or Tenant Cache Data Spill

**Action Steps:**
1. **Instant Revocation (cluster-wide when `LOOM_DISTRIBUTED_SYNC=true`):**
   ```bash
   curl -X POST http://127.0.0.1:8080/admin/keys/revoke \
     -H "Authorization: Bearer $LOOM_ADMIN_KEY" \
     -H "Content-Type: application/json" \
     -d '{"key_id": "compromised-key-id"}'
   ```
2. **Instant O(1) Tenant Cache Purge (zero cross-tenant impact):**
   ```bash
   curl -X POST http://127.0.0.1:8080/admin/cache/purge \
     -H "Authorization: Bearer $LOOM_ADMIN_KEY" \
     -H "Content-Type: application/json" \
     -d '{"tenant_id": "affected-tenant"}'
   ```
3. Audit `GET /admin/audit` and immutable JSONL billing logs (`LOOM_BILLING_JSONL_PATH`) for forensic attribution.

---

## 6. Automated Disaster-Recovery Failover Drill

Run the repeatable offline DR drill before production upgrades:

```bash
python3 scripts/dr_drill.py
```

The drill verifies: (a) live primary-tier failure failover, (b) brain-outage Tier 3 safe-default + edge injection defense, (c) atomic policy hot-reload validation/rejection, and (d) instant key revocation + O(1) tenant cache invalidation.
