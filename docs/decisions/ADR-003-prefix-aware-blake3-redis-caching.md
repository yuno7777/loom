# ADR-003: Prefix-Aware Blake3 Redis Caching

## Status
Accepted

## Context
Production chat workloads follow Zipfian distributions with repeated prompts and shared multi-turn system/conversation prefixes. Re-routing and re-generating identical prompts wastes both decision-plane compute and upstream token spend.

## Decision
Compute two deterministic `blake3` hashes in `rust/loom-proxy/src/cache.rs` over canonicalized messages (trimmed strings, lowercased roles, deterministically sorted JSON keys):
- `loom:cache:full:<blake3(model_override | stream_flag | canonical_messages)>` for exact JSON and SSE chunk-replay hits.
- `loom:cache:prefix:<blake3(canonical_messages[0..prefix_window_messages])>` for observing multi-turn prefix reuse (`loom_prefix_cache_hits_total`).

Store entries in Redis 7 with configurable TTL (`3600s`), support `X-Loom-Cache-Bypass: true`, and fail open to upstream if Redis is unreachable.

## Consequences
- **Positive:** In Suite B (10,000 Zipfian requests, `s=1.15`), Redis caching achieved a **71.16%** full cache hit rate, **0.845 ms** p50 proxy overhead, and **\$2.41436** saved over 10k requests. In Suite A, cached throughput reached **21,086.69 RPS** across 2,000,000 requests.
- **Positive:** `blake3` is cryptographically collision-resistant and significantly faster than SHA-256 on modern x86_64/ARM64 CPUs.
- **Trade-off:** Exact-match full caching does not match semantically equivalent paraphrases (semantic vector caching was intentionally deferred to avoid embedding latency and false-positive cache hits).

## Alternatives Considered
- **In-process LRU only:** Cannot share cache state across horizontally scaled `loom-proxy` replicas.
- **Vector / semantic similarity cache:** Higher hit rate on paraphrases, but adds embedding latency and risks returning subtly wrong answers for numeric or code-sensitive prompts.
