# Kubernetes Deployment & Redis High-Availability Architecture

Loom keeps its **data plane (`loom-proxy`)**, **control plane (`loom_brain`)**, and **shared L2 cache (`Redis`)** completely decoupled so each tier scales independently on its own bottleneck.

## 1. Helm Quickstart

```bash
# 1. Create secrets (API keys, internal proxy<->brain token, provider credentials)
kubectl create secret generic loom-gateway-secrets \
  --from-literal=LOOM_API_KEYS="k-admin:ops:admin:sk-admin-prod-secret,k-team-a:team-a:inference:sk-team-a-secret" \
  --from-literal=LOOM_INTERNAL_AUTH_TOKEN="$(openssl rand -hex 32)" \
  --from-literal=OPENAI_API_KEY="sk-..."

# 2. Install or upgrade the Helm chart
helm upgrade --install loom deploy/helm/loom \
  --namespace loom --create-namespace \
  --set redis.url="rediss://redis-ha.loom.svc:6379"
```

## 2. Independent Plane Scaling

| Plane | Bottleneck | Default HPA Range | Memory Footprint |
| --- | --- | --- | --- |
| `loom-proxy` (Rust) | Network I/O, TLS, SSE fanout, L1 TinyLFU | 2 – 20 replicas (65% CPU) | ~20 – 128 MiB |
| `loom-brain` (Python Fast-First CPU) | INT8 feature scoring + safety screening | 2 – 12 replicas (70% CPU) | ~180 – 512 MiB |
| `loom-brain` (Optional GPU Laya) | ModernBERT 421M forward passes | Separate GPU nodepool | ~4 – 8 GiB VRAM |

> **Zero-hop option:** For extreme sub-millisecond edge deployments where external LLM escalation is not needed, set `LOOM_EMBEDDED_ROUTER=true` on `loom-proxy` to run routing + safety directly in Rust without deploying `loom-brain`.

## 3. Redis HA Topology & Distributed Replica Sync

- **Recommended Production Topology:** Managed Redis with automatic primary failover (AWS ElastiCache Multi-AZ, GCP Memorystore HA, or Bitnami Redis Sentinel) configured with `--maxmemory-policy allkeys-lru` and TLS (`rediss://`).
- **Two-Layer Resilience:** Every `loom-proxy` replica holds a bounded L1 TinyLFU cache (`64 MiB` default). If Redis experiences a failover pause, `loom-proxy` fails open within `50 ms`, serves hot keys from L1, and reconnects automatically in the background.
- **Cross-Replica State Sync (`LOOM_DISTRIBUTED_SYNC=true`):**
  - API key revocations (`POST /admin/keys/revoke`) broadcast to `loom:dist:revoked_keys` and sync across all replicas every 5 seconds.
  - Per-tenant cache purges (`POST /admin/cache/purge`) atomically increment `loom:epoch:<tenant>` in Redis for instant cluster-wide O(1) invalidation.
