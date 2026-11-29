# ADR-004: Per-Tier Circuit Breaker & Automatic Failover

## Status
Accepted

## Context
Inference providers frequently experience transient rate limits (`429`) and gateway errors (`502`/`503`/`504`). Surfacing these errors directly to end users breaks applications, while blindly retrying the same failing tier amplifies tail latency and thundering herds.

## Decision
Implement a lock-free `DashMap`-backed per-tier circuit breaker (`Closed` -> `Open` after `5` consecutive failures -> `HalfOpen` after `15,000 ms` allowing up to `2` probes) in `rust/loom-proxy/src/circuit_breaker.rs`, paired with policy-driven `failover_chain` traversal in `configs/routing_policy.yaml`. On `429`/`5xx`/transport error or an open circuit, `loom-proxy` transparently fails over to the next healthy tier within the same HTTP request and emits `loom_failover_total` and `loom_circuit_breaker_state` metrics.

## Consequences
- **Positive:** In Suite C (`oha_chaos_failover.json`), under **50% primary-tier fault injection** (35% `429` + 15% `502` on `local_small`) across **50,000** uncached requests, Loom returned **50,000 / 50,000 HTTP 200 OK** (0 dropped requests) via **35,073** automatic failovers.
- **Trade-off:** Failing over from `local_small` to `local_medium` temporarily increases per-token cost during an outage, which is explicitly reflected in `X-Loom-Tier` and `X-Loom-Cost-Saved-Usd`.

## Alternatives Considered
- **Client-side retries only:** Exposes transient errors to every SDK caller and lacks shared per-tier health state across requests.
- **Exponential backoff on the same tier:** Inflates tail latency during sustained provider rate-limit windows instead of immediately shifting load to a healthy fallback tier.
